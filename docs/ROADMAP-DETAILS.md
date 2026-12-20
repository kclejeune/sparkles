# Roadmap engineering appendix

The [product roadmap](ROADMAP.md) sets the delivery order. This appendix
defines how to verify each change and where to find its design. Start with
the [delivery checks](#delivery-checks). The numbered items give the scope
of the work shared across checks.

## Contents

- [How the roadmap is organized](#how-the-roadmap-is-organized)
- [Delivery checks](#delivery-checks)
- [Delivery priorities](#delivery-priorities)
  - [Wave D. Foundation contracts and verified baselines](#wave-d-core-database-and-standards-completeness)
  - [Wave E. Scale evidence and the agent memory reference workflow](#wave-e-competitive-benchmarks-and-scale-optimization)
  - [Wave F. Release, adoption and reliable operation](#wave-f-bindings-parity-web-ui-and-operational-completion)
  - [Wave G. Evidence-gated breadth and distributed operation](#wave-g-evidence-gated-breadth-and-distributed-operation)
  - [Parallel execution map](#parallel-execution-map)
  - [Acceptance by milestone](#acceptance-by-milestone)
- [Demo portfolio](#demo-portfolio)
- [Open Knowledge Graphs catalog and comparators](#open-knowledge-graphs-catalog-and-comparators)
- [Benchmark and comparison plan](#benchmark-and-comparison-plan)
- [Tracks and decisions](#tracks-and-decisions)
- [Completion paths for partially complete specs](#completion-paths-for-partially-complete-specs)
- [Tier 1. Now](#tier-1-now)
- [Tier 2. High-impact features and the scale foundation](#tier-2-high-impact-features-and-the-scale-foundation)
- [Tier 3. Big bets](#tier-3-big-bets)
- [Tier 4. Worth doing, not urgent](#tier-4-worth-doing-not-urgent)
- [Tier 5. Backlog](#tier-5-backlog)
- [Tier 6. Later operational completion](#tier-6-later-operational-completion)
- [Tier 7. Compatibility leftovers](#tier-7-compatibility-leftovers)
- [Completed](#completed)
- [Keeping this current](#keeping-this-current)

## How the roadmap is organized

The delivery checks come first. The waves then order the remaining shared
contracts, workloads and release gates. The seven tiers rank eligible work by
impact, effort and dependencies. Adopted release and capability requirements
take precedence over new breadth even when a requirement sits in a lower tier.
A deferred adopted requirement keeps its capability partial.

Item numbers are permanent and carry no priority. New items take the next unused
number. Each row describes the remaining work and links to its design and
acceptance. Parent rows index their numbered phases. Extensions use the
spec Outcome's roadmap follow-ups. Shared fixtures, comparisons and
implementations count once, with their distinct acceptance cases preserved.

The [capability matrix](CAPABILITIES.md#capability-status) records status.
Complete scope is available in full. Partial scope has a usable subset and
named gaps. In-progress work has started but remains pending on main. Planned
work includes designs awaiting implementation. Size estimates run from S for
days, M for one to two weeks and L for several weeks to XL for a quarter or more.
Value estimates in Tiers 1 to 3 describe expected impact.

## Delivery checks

All Pre-Wave D delivery checks (Steps 1 through 4, including
[Test the limits](#test-the-limits)) are complete, and the Wave D core database
and standards batches have landed and are archived in the
[changelog](../CHANGELOG.md#wave-d) and in the affected
[specification outcomes](specs/README.md). Thirty-four items remain open across
Wave D (`D1`–`D4`, `D6`–`D11`), and all twelve Wave E implementation
workstreams (`E1`–`E12`) have landed with quiet Intel timing confirmations
remaining before Wave F. Extension evaluations are recorded in the
[extension decision records](specs/EXTENSION-DECISIONS.md), and the quiet Intel
Pre-Wave D baseline, matched two-revision gate and bisect records live in the
[synthetic benchmark results](benchmarks/synthetic/RESULTS.md#pre-wave-d-quiet-intel-baseline).

Work on independent checks in parallel as soon as their inputs are stable.
A change to a shared interface needs one agreed example of success and one
of failure before the clients implement it. Ship verified improvements in
small releases throughout this sequence.

A required check passes when its example works against the assembled build.
For experiments, record the measured outcome. Collect baselines early. The
table below lists the prerequisites that remain before later waves and pursued
Wave G extensions begin.

| Before starting | Verify first |
|---|---|
| Classification and repair in the Workbench | Verify profile selection and routing. Pin classification, comparison and explanation endpoints to the authorized revision. Share one fixture across 457 and 1381, including arbitrary axioms. |
| Adaptive limits | Measure memory and disk use, then validate common units and ceilings. Never raise a limit set by an operator. |
| Portable read receipts | Verify inference and view overrides, freshness, output schema and the identity of the displayed result. |
| Executable answer contracts for merges | Validate portable read receipts and C31 merge requests (1139), then test access changes, moved heads, expiry and incomplete evaluations. |
| Lossless Arrow result batches | Keep cursor buffers within their originating query credit across bindings and validate Arrow batch lifetimes before adoption. |
| Deferred extensions | Reopen first changed answer, retrieval explanations, federated consistency records or offline reproductions only when the prerequisites and evidence in [extension decisions](specs/EXTENSION-DECISIONS.md) are met. |

### Test the limits

Pre-Wave D scale checks are complete and archived in the
[changelog](../CHANGELOG.md#test-the-limits), the
[synthetic benchmark results](benchmarks/synthetic/RESULTS.md#pre-wave-d-quiet-intel-baseline),
the [X19 Outcome](specs/X19-charged-buffers/SPEC.md#outcome) and the
[quiet-forge directed closure comparison](benchmarks/reasoning/RESULTS.md#directed-closure).
All remaining task rows for this step are closed, and the measurement guidance
below stays in place for Wave D follow-up work.

#### Storage and queries

For join planning and the bounded exchange, use an isolated build of the
existing executor candidate. Pin its revision and compare both variants on
that build. These measurements inform the design. They neither require nor
authorize the Wave D merge. After the merge, repeat the comparisons against
the integrated executor before adopting either change under 454 (`E12`) or 857
(Wave G).

## Delivery priorities

Keep a single editor for each shared manifest, store hook, fixture, server
registration and generated client. Time both revisions on the same quiet Intel
host. Wave D prioritizes the >5% algorithmic regressions and unresolved Stage 5
kept-path costs in item 1754, the encoder and demand-closure costs in 1195 and
1244, and the persistent-map check in 1246, while the remaining sub-5% and
layout-only query entries in 1754 and the F24 EL/Horn layout ledger in 1028
remain intact for post-merge re-baseline in Wave G.

After the delivery checks, Waves D through F cover **179 v1 items**
organized into **31 conflict-free workstreams** (`D1`–`D4`, `D6`–`D11`,
`E1`–`E12`, `F1`–`F9`) across **9 parallel execution batches**. Wave G holds
**310 evidence-gated post-release items** and the deferred tail phases of
narrowed v1 umbrellas so that multi-quarter rewrites and speculative breadth do
not block the initial release. The existing correctness, conformance,
performance and resource gates apply throughout.

### Release

The first release fixes the reader compatibility window and includes F05
whole-server and multi-dataset backup. The delivered X16 Phase 1 format cutoff
and dataset-local codec settings in 343 provide the baseline. Publish language
packages under 58 (Linux, macOS and Windows x64/arm64 plus Python async admin
coverage) and server binaries and containers under 59 after Wave F passes.
Extended X12 compatibility checks in 60 (deprecation signaling and metrics/MCP
harnesses), later encryption phases in 65, replication implementation in 66 and
the work in 47, 92, 466, 468 and 785 follow the release in Wave G. Wave E
delivers a bounded agent reference workflow (Demo 2.1) ahead of broader
ecosystem work in 468.

### Engine, memory and ontology prerequisites

#### Wave A. Engine quality and consolidation

Items 7 and 453 carry the remaining executor merge and conformance work into
Wave D (`D10`). Wave E uses the qualified post-merge baselines to select
measured engine improvements, including factorized join estimation (`E12`,
item 454) and partitioned vocabularies with tiered hot/cold storage segments
(`E11`, item 455), while bounded exchange (857), ripple joins (947, 952) and
parallel grouping tuning (1066) stay in Wave G.

#### Wave B. Memory and entities

C25 evidence, A01 shared entity resolution, C27 time semantics and Phase 1 and
core Phase 2 maintained analyses over C26 underpin the remaining valid-time UI,
expiry and binding-parity work in 341 (`D1`) and the agent memory reference
workflow in Wave E (Demo 2.1).

#### Wave C. Ontology and data platform

Item 71's F21 axiom model underlies OWL syntax, classification and Workbench
editing. Verified catalog loads, gate suites, protected merges and Git ref
imports provide the baseline for 458–460. Local publishing is available under
item 461. [Publishing Outcome](specs/C32-linked-data-publishing/SPEC.md#outcome)

Item 457 delivers its v1 core in `F4`: complete Manchester documents,
refactoring, semantic diffs, the external DL bridge, arbitrary-axiom
justifications and the read-only U07/U12 schema diagram, paired with
classifier-backed frames in 1380 and 1381 (`E9`). OML textual import (977),
locality extraction (1731), semantic SSSOM certification (1733) and
OWL-to-SHACL closed-world compilation (1330) are deferred to Wave G.

Catalog v1 work in 458 (`E5`) covers verified credentialed ingestion, resumable
downloads (1390), manifest retention past commit pruning (1391), search and
OLS4 licence gates (1470, 1472) and vocabulary lock-bump proposals needed by
Demo 2.4. Automatic remote mirroring, X18 fragment composition (following 455),
offline copy licence gates (1471) and Croissant export (526) are deferred to
Wave G. Protected merges in 459 (`E6`, `F1`, `F5`) deliver merge requests
(1139), preview verdicts (1375), lint checks (1138), managed runs-graph
registration (1378), configurable gate bounds (1455), CLI/MCP/binding controls
(1376) and UI controls (1456). Gated replays (1377), graph-restricted MCP
merges (1457), assertion-aware checks (1163), semantic conservativity gates
(1730) and multi-vocabulary per-branch governance extensions (1655–1659) are
deferred to Wave G.

Native classification uses input-selected attempts, retained classifications
and affected-module maintenance. For v1, item 603 (`D8`, `E9`) finishes the
remaining ontology scale and off-writer classification hold-time measurements
(`539`, `1497`) and quiet Intel default-route confirmations (`1605`, `1690`,
`1621`), keeping DL explicitly bounded with strict refusal alongside the
external DL bridge. Full DL tableau search
(895), the global rooted selection proof (1220), counted wine ablations (1705),
rooted scheduling cases (1540), root-unit development files (1410), the EL/Horn
layout ledger (1028) and the ORE outlier tail are deferred to Wave G. See
[Native DL acceptance](#native-dl-acceptance).

### Wave D. Core database and standards completeness

Wave D closes the remaining shared contracts, adaptive compaction, Object Lock
CLI recovery and the F11 §6.4 backup chunking and codec measurement gate,
unified executor mode removal and Intel timing gates, external performance gates
for the F23 reasoner maintenance core and derivation records, view write-screen
verification, ontology scale and off-writer classification measurements, and C25
evidence read-contract `reviewedOnly` and demand/witness follow-ups across 10
remaining workstreams (34 items).

| Workstream | Items and goal | Primary module ownership | Dependencies | Conflict group |
|---|---|---|---|---|
| **D1** | `341` — Complete C27 valid-time event-time UI controls, C26 expiry and F22 invalidation integration, and `evidence.project_validity` binding parity (converging with `F5`). | `crates/sparkles-core/src/evidence/`, `crates/sparkles-runtime/src/jobs/`, `ui/src/` | None | `CG-EVIDENCE` |
| **D2** | `935` (v1 sanity check) — Run one quiet Intel idle-overhead check confirming writer tail latency under mixed reads and writes without jobs matches the pre-control-log baseline. | `crates/sparkles-core/src/control.rs`, `docs/benchmarks/` | None | `CG-INTEL-BENCH` |
| **D3** | `14`, `848`, `409` — Complete adaptive compaction thresholds and embedded auto-compaction (`14`), cold-open `vocab.idx` v2 measurements at 10.5M and billion scale (`848`), and quiet Intel timing for C29 controlled preparation (`409`). | `crates/sparkles-core/src/store/`, `crates/sparkles-core/src/vocab/`, `crates/sparkles-core/src/access/`, `crates/sparkles-runtime/src/compaction.rs` | None *(serialize after `D10` on `vocab/`)* | `CG-CORE-STORE`, `CG-INTEL-BENCH` |
| **D4** | `1336`, `1755` — Expose CLI and HTTP operator commands for exporting, checking and restoring external S3 Object Lock `ProtectedVersions` inventories over the delivered `sparkles-backup` library recovery API (`1336`), and run the F11 §6.4 / A11 10.5M-quad (1% and 10% new terms) upload-byte measurement gate to decide FastCDC default enablement and record comparative evidence for the reserved repository zstd codec (`1755`). | `crates/sparkles-backup/src/`, `crates/sparkles-runtime/src/backup/`, `crates/sparkles-server/src/cli/commands/backup/` | None | `CG-BACKUP` |
| **D6** | `456`, `837`, `836` — Complete quiet Intel and Nemo external performance and parity gates for the shared F23 maintenance core (`837`) and compact columnar derivation records (`836`, plus the non-recursive-strata counts experiment), keeping `456` open until `D11`, `E8` and `E10` close. | `crates/sparkles-reasoner/src/maintain.rs`, `crates/sparkles-reasoner/src/tier/`, `crates/sparkles-reasoner/src/incremental.rs`, `docs/benchmarks/` | None | `CG-REASONER-CORE`, `CG-INTEL-BENCH` |
| **D7** | `226` — Run quiet Intel or qualified write-screen verification across view-free and view-attached commits for commit-path change-ring copy cost, persistent WAL variance and view-pass deltas. | `crates/sparkles-incremental/src/`, `docs/benchmarks/` | None | `CG-INCREMENTAL`, `CG-INTEL-BENCH` |
| **D8** | `539`, `1497` — Run F21 A7 scale measurements on LUBM-1000 and large OBO ontologies (`539`) and measure before/after writer hold time for off-writer classification publication on SNOMED CT (`1497`). | `crates/sparkles-owl/src/classify/`, `crates/sparkles-owl/src/read/`, `docs/benchmarks/` | None | `CG-OWL-CLASSIFY`, `CG-INTEL-BENCH` |
| **D9** | `527`, `1134`, `1240` — Run both quiet-host F05 A5 p99 < 5 ms backup lock-hold confirmations (`527`), record the Boat or local A/A noise qualification for `bench:remote-writes` (`1134`), and qualify optional active early stopping in `scripts/timing-kit.py` (`1240`). | `crates/sparkles-core/src/store/backup.rs`, `crates/sparkles-backup/src/restore/tests.rs`, `scripts/writes-remote.sh`, `scripts/timing-kit.py`, `docs/benchmarks/` | None | `CG-CI-SCRIPTS`, `CG-INTEL-BENCH` |
| **D10** | `453` (v1 merge), `7` (12t Intel), `1144`, `1185`, `1187`, `1192`, `1754` (>5% algorithmic regressions and Stage 5 kept-path costs), `534` (v1 core), `293` (v1 core), `1195`, `84`, `854`, `855`, `1197` — Close remaining X19 charged-buffer gates (spooled merge writer `create_charged` and `cursor_alloc_audit.rs` allowance under `1144`/`1192`, X19 criterion 4 instruction counts and Intel timing under `1185`/`1187`/`1192`, and eager arithmetic `FILTER` heap parity under `453`), confirm quiet Intel timing for the D10 kernel, strict vocab (`1088`), ID-filter (`855`), dense-int BIND (`293`) and encoder (`1195`) improvements alongside remaining >5% regressions (`1754`, `534`), settle conditional merge (`854`) and EXISTS key-set warm-up (`1197`), finish non-star n-ary planning (`84`), and complete full X14 mode removal (`453`) with the 12-thread Intel gate (`7`). | `crates/sparkles-core/src/sparql/`, `crates/sparkles-core/src/vocab/` | None | `CG-SPARQL-EXEC`, `CG-CORE-STORE`, `CG-INTEL-BENCH` |
| **D11** | `18`, `558`, `190` (v1 core), `1244` — Replace the conservative C25 evidence read-contract `reviewedOnly` fallback (`LegacyReviewedOnlyHideInferred`) with provenance-aware filtering over derived facts (`18`), finish allocator-exact witness accounting for node/support spare capacity and table growth (`558`), confirm quiet Intel LUBM 10u demand latency and `reasoning=auto` dispatch over fresh materialization (`190`), and count/time `owl-rl` uncached demand `q5` and `q6` closure costs (`1244`). | `crates/sparkles/src/evidence/contract.rs`, `crates/sparkles-reasoner/src/witness.rs`, `crates/sparkles-reasoner/src/query.rs`, `crates/sparkles/src/reasoning/auto.rs`, `docs/benchmarks/` | None | `CG-REASONER-CORE`, `CG-INTEL-BENCH` |

### Wave E. Competitive benchmarks and scale optimization

All twelve Wave E implementation workstreams (`E1` through `E12`) have landed
on `main` (see the [Wave E changelog](../CHANGELOG.md#wave-e)). Remaining Wave E
exit work consists of quiet Intel timing confirmations for `E1` Part 2 (`700`,
`996`, `40`, `88`, `91`, `1246`, `600`, `448`, `170` and core benchmark cells),
`E5` (`1472`), `E9` Part 2 (`1605`, `1690`, `1621`, `736`), `E11` (`1490`,
`847`, `1097` and Format 6 timing gates) and `E12` (X15 query screens including
large predicates over eight blocks and short WatDiv `F`/`C` queries).

| Workstream | Status and remaining exit gates | Primary module ownership | Dependencies | Conflict group |
|---|---|---|---|---|
| **E1** | Part 1 landed (`stats.bin` Reader 17 in `700`, small-write feeds in `996`, cache alignment in `40`/`88`, bounded `q4` streaming in `91`). Part 2 quiet Intel confirmations (`700`, `996`, `40`, `88`, `91`, `1246`, `600`, `448`, `170` and core cells `1`/`452`) remain open. | `crates/sparkles-core/src/sparql/stats.rs`, `crates/sparkles-core/src/store/`, `crates/sparkles-core/src/commit.rs`, `crates/sparkles-runtime/src/server_memory/`, `docs/benchmarks/` | `D10`, `D3`, `D9` | `CG-CORE-STORE`, `CG-INTEL-BENCH` |
| **E2** | Implementation landed (`1031`, `1030`, `24`, `34`, `82`, `35`, `250`, `251`, `50`, `75`). Cell 4 1M-vector hybrid benchmark qualification tracks with `1` and `452`. | `crates/sparkles-text/src/`, `crates/sparkles-geometry/src/`, `crates/sparkles-core/src/text/`, `crates/sparkles-core/src/vector/`, `crates/sparkles-core/src/geo/`, `crates/sparkles-core/src/access/`, `crates/sparkles-server/src/cli/commands/serve.rs`, `crates/sparkles-server/src/cli/commands/index.rs` | `D10`, `D3` | `CG-SEARCH-GEO` |
| **E3** | All implementation items (`593`, `263`, `717`, `718`, `503`, `262`, `270`) have landed on `main`. | `crates/sparkles-assist/src/ask/`, `crates/sparkles-assist/src/graphrag/`, `crates/sparkles-mcp/src/` | `D10` | `CG-ASSIST-MCP` |
| **E4** | C33 shape templates, composite tools, memory parity (`462` core) and the deterministic Demo 2.1 replay suite have landed on `main`. | `crates/sparkles-mcp/src/memory_cmd/`, `crates/sparkles-memory-import/src/`, `crates/sparkles/`, `docs/` | `D1`, `E2`, `E3` | `CG-ASSIST-MCP` |
| **E5** | C30 resumable downloads (`1390`), persistent manifests (`1391`, Reader 14), licence gates (`1470`) and credentialed ingestion (`458` core) have landed. Quiet Intel timing for Graph Store licence checks (`1472`) remains open. | `crates/sparkles/src/catalog/`, `crates/sparkles-runtime/src/resources/` | `D4` | `CG-CATALOG-GOV` |
| **E6** | C31 merge requests (`1139`), preview verdicts (`1375`), lint checks (`1138`), managed `urn:x-sparkles:checks:runs` registration (`1378`) and configurable gate bounds (`1455`) have landed on `main`. | `crates/sparkles/src/gate/`, `crates/sparkles-http/src/branches.rs`, `crates/sparkles-http/src/governance.rs`, `crates/sparkles-runtime/src/governance/` | `D8`, `E5` | `CG-CATALOG-GOV` |
| **E7** | F13 `view.json` format 3 (branch selection, `keepCommits` and provenance), WebSocket live queries (`423`), parallel passes (`223`), branch views (`427`), inferred views (`221`) and `view:witness`/`view:why` provenance (`429`) have landed on `main`. Asynchronous `graph` views and `declassify: true` (`420`) remain open in Wave G. | `crates/sparkles-incremental/src/`, `crates/sparkles-core/src/view_contract/`, `crates/sparkles-http/src/live.rs` | None | `CG-INCREMENTAL` |
| **E8** | Maintained SHACL-AF/SPIN rules (`958`), recursive incremental SHACL (`78`) and F13-maintained demand tables (`19` Phase 3) have landed. Cell 5 100M-quad qualification tracks with `1` and `452`. | `crates/sparkles-reasoner/src/shacl_af.rs`, `crates/sparkles-reasoner/src/tables.rs`, `crates/sparkles-reasoner/src/query.rs`, `crates/sparkles-shacl/src/incremental/` | `D11`, `D8` | `CG-REASONER-CORE` |
| **E9** | Part 1 landed (`1380`, `1381`, `559`, `736` implementation, `749`, `1297`). Part 2 quiet Intel confirmations (`1605`, `1690`, `1621`, `736` release measurement and Cell 1) remain open. | `crates/sparkles-owl/src/`, `crates/sparkles-ontology/src/`, `crates/sparkles-http/src/ontology/` | `D8`, `D11` | `CG-OWL-CLASSIFY` |
| **E10** | Bounded F16 Phases 2–4 landed (`storage=layer`, canonical `owl:sameAs` representatives, incremental equality and immediate propagation for positive single-atom relabeling rules under `9`). Durable block-file derived storage, query presentation modes and general concurrent scheduling remain open under `9`. | `crates/sparkles-reasoner/src/tier/`, `crates/sparkles-reasoner/src/equiv.rs`, `crates/sparkles-reasoner/src/engine/`, `crates/sparkles-reasoner/src/maintain.rs`, `crates/sparkles-core/src/store/` | `E8`, `E1` | `CG-REASONER-CORE`, `CG-CORE-STORE` |
| **E11** | Implementation landed (`1490`, `847`, `1097`, Format 6 Reader 15 with partial compaction, library-level X17 tiering Reader 16 and `--lazy-open`/`--idle-unload` under `455`). Quiet Intel gates for `1490`, `847`, `1097` and Format 6 plus server tier configuration (`455`, `1764`) remain open. | `crates/sparkles-core/src/store/`, `crates/sparkles-core/src/vocab/`, `crates/sparkles-core/src/index.rs`, `crates/sparkles-core/src/builder/` | `D3`, `E1` *(serialize after `E10` on `store/`)* | `CG-CORE-STORE`, `CG-INTEL-BENCH` |
| **E12** | Implementation landed (`697`, `698` with a deterministic 8 single-column interior-read limit, `699`, `875`–`878`, `454`). Quiet Intel X15 query screens covering large predicates over 8 blocks and short WatDiv `F`/`C` queries remain open. | `crates/sparkles-core/src/sparql/plan.rs`, `crates/sparkles-core/src/sparql/joinorder/`, `crates/sparkles-core/src/sparql/charsets.rs`, `crates/sparkles-core/src/sparql/stats.rs`, `crates/sparkles-core/src/sparql/join/` | `D10`, `E1` | `CG-SPARQL-EXEC` |

The mixed-load pilot targets eight hours at 100M quads on a recorded 16 GiB
machine, 1,000 durable changes per second, 16 concurrent readers and interactive
p99 below 100 ms. Verify acknowledged writes, snapshot identity and queue bounds.
At 1M vectors, target recall@10 of 0.95 against an authorized exact oracle,
engine-only hybrid p95 below 50 ms at declared selectivities, and zero
unauthorized outputs. Publish baseline results and missed pilot targets
separately from regression gates.

### Wave F. Bindings parity, web UI and operational completion

Wave F closes bindings and MCP parity, server/protocol gaps, streaming Git sync,
Ontology/Thesaurus Workbench and Web UI workflows, container headroom and v1 API
compatibility, release packaging, the installed-artifact restore gate (with
Demos 2.1 and 2.4 and Cell 12) and final documentation across 9 conflict-free
workstreams (73 distinct items; items `901` and `1762` span two workstreams).

| Workstream | Items and goal | Primary module ownership | Dependencies | Conflict group |
|---|---|---|---|---|
| **F1** | `424`, `425`, `901` (bindings/MCP), `913`, `1339`, `1376`, `1355`, `1212`, `946`, `329`, `404`, `1762` (TS `admin.ts`) — MCP view tools (`424`), Node and JVM view APIs (`425`), Python/Node/JVM parity for durable jobs (`901`), query-time reasoning (`913`), kept classification selectors (`1339`), C31 gate management (`1376`), stored queries `--server` and bindings (`1355`), callback panic-payload safety (`1212`), sorted batch probe and Node checks (`946`, `329`), Python mapping cancel (`404`), TypeScript fetch-report fields (`1762`), plus shared snapshot-stats binding wrappers from `8`. | `crates/sparkles-py/src/`, `crates/sparkles-node/src/`, `crates/sparkles-ffi/src/`, `js/`, `jvm/`, `crates/sparkles-mcp/src/mcp/` | `D10`, `E4`, `E6`, `E7`, `F2` | `CG-BINDINGS`, `CG-ASSIST-MCP` |
| **F2** | `8`, `45`, `49`, `51`, `52` (v1 core), `76`, `401`, `1125`, `1340`, `1341`, `1342`, `1349`, `234`, `236`, `238`, `239`, `450`, `25` (v1 core) — F14 Graphalytics harness and shared snapshot stats (`8`); SERVICE out-of-order streaming JSON, metrics, admin route, budget reserve and `imports=fetch` cancellation (`1125`, `1340`–`1342`, `1349`); Jena/Fuseki and ARQ completion (`76`, `51`); remote/archive cloning and paused views in memory clones (`45`, `401`); v1 F06 history (`52`); write previews (`49`); P03 dynamic dispatch (`25`); F19 Phase 1 mapping fixes (`234`, `236`, `238`, `239`, `450`). | `crates/sparkles-graph/src/`, `crates/sparkles-mapping/src/`, `crates/sparkles-core/src/sparql/svcread.rs`, `crates/sparkles-core/src/sparql/arqpf.rs`, `crates/sparkles-core/src/history/`, `crates/sparkles-core/src/preview.rs`, `crates/sparkles-http/src/fuseki/`, `crates/sparkles-http/src/dry_run.rs`, `crates/sparkles-http/src/mappings.rs`, `crates/sparkles-runtime/src/clone.rs`, `crates/sparkles-runtime/src/fuseki_config/` | `D10`, `D3` | `CG-HTTP-API` |
| **F3** | `1601`, `1602`, `1603`, `1604`, `685` — Streaming net-change Git imports (`1602`), per-dataset Git sync roots (`1601`), webhook rate limiting and run coalescing (`1603`), clone and restore tracking-branch support (`1604`), and ROBOT CLI `--server` mode (`685`). | `crates/sparkles/src/git/`, `crates/sparkles-runtime/src/git_sync.rs`, `crates/sparkles-server/src/cli/commands/git.rs`, `crates/sparkles-server/src/cli/commands/ontology.rs` | `D4` | `CG-JOBS-CONTROL` |
| **F4** | `457` (v1 core), `610`, `611`, `638`, `639`, `657`, `658`, `659`, `660`, `706`, `707`, `741`, `751`, `765`, `1045`, `1631`, `662`, `1762` — Complete Workbench Ontology and Thesaurus core: Manchester syntax, refactoring, semantic diff, external DL bridge and read-only schema diagram (`457`), server IRI minting (`610`), branch write grants (`611`), persisted/at-commit/CJK/unified entity search (`657`–`660`), large thesaurus paging and cross-dataset labels (`638`, `639`), edit-mode forms and fast first preview (`706`, `707`), wide-level paging (`741`), deleted-entity navigation (`751`), blank-node history (`765`), mobile card order (`1045`), CoeditHub query-pool admission (`1631`), cached RL DL-query (`662`), and justification cap and head scan budget alignment (`1762`). | `ui/src/routes/workbench/`, `ui/src/routes/browse/`, `crates/sparkles-http/src/ontology/`, `crates/sparkles-owl/src/manchester/`, `crates/sparkles-owl/src/transform/` | `E9` | `CG-UI-WORKBENCH`, `CG-OWL-CLASSIFY` |
| **F5** | `426`, `901` (UI), `27` (v1 core), `53`, `285`, `612`, `614`, `642`, `986`, `121`, `1350`, `1456`, `689`, `690`, `140` (v1 core) — Views and Live Results UI (`426`), Durable Jobs and Delivery UI (`901`), running-query registry and cancel-by-ID (`27` core), C31 gate controls UI (`1456`), inference settings UI (`53`), `Why?` cell explanations (`285`), node-level `sh:or`/`sh:xone` and blank-named graph forms (`612`, `614`), unscoped `If-Match` preconditions (`642`), combined SHACL+ShEx guard editor (`1350`), conclusive fix previews (`121`), query-time reasoning helpers (`986`), Explore branch facets and month buckets (`140` core), and remaining command palette and keymap bindings (`689`, `690`). | `ui/src/routes/query/`, `ui/src/routes/explore/`, `ui/src/routes/admin/`, `ui/src/routes/datasets/`, `ui/src/lib/`, `crates/sparkles-shacl/src/form/`, `crates/sparkles-http/src/forms.rs` | `E7`, `E6`, `D11` | `CG-UI-APP` |
| **F6** | `1735`, `1739`, `1757`, `60` (v1 core) — Wire cgroup v1 and v2 container memory headroom (`1735`), versioned deployment limit settings and text/spatial/vector admin API compatibility (`1739`), `Sparkles-Write-Source` OpenAPI schema (`1757`), and X12 Phase 4 v1 HTTP, CLI, library and OpenAPI stability checks with verbose version reporting (`60` core). | `crates/sparkles-runtime/src/startup.rs`, `crates/sparkles-runtime/src/settings/`, `crates/sparkles-runtime/src/server_memory/`, `crates/sparkles-openapi/src/`, `scripts/` | `F2`, `E2`, `E6` | `CG-HTTP-API`, `CG-CI-SCRIPTS` |
| **F7** | `58` (v1 core), `59` — Finalize release publication pipelines for PyPI, Maven Central and npm (`58` core: Linux, macOS and Windows x64/arm64 plus Python async admin coverage) and server binaries and container images with bundled CA certificates and provenance (`59`), verified against `D9`'s glibc floor (`800`). | `.github/workflows/`, `Dockerfile`, `deploy/`, `nix/`, `js/package.json`, `jvm/build.gradle.kts`, `crates/sparkles-py/` | `D9`, `E11`, `E12`, `F1`, `F6` | `CG-CI-SCRIPTS`, `CG-BINDINGS` |
| **F8** | **Wave F Exit Gate & Demo 2.4** — Run full multi-dataset restore on installed artifacts from `F7` (retained branches, pinned C25 evidence, paused C26 jobs, search indexes and changed grants; report replay depth, RTO/RPO and elapsed time to authorized reads and writes); verify **Demo 2.1**, **Demo 2.4** (Public Health Outbreak Surveillance using `E5`/`E6`) and Cell 12 embedded startup on a quiet Intel host. | `testsuite/`, `scripts/`, `docs/benchmarks/` | `F7`, `E4`, `E10`, `E11`, `E12`, `F3`, `F4`, `F5` | `CG-RELEASE-GATE` |
| **F9** | `742` and **v1 Docs & Release Refresh** — Refresh `docs/CAPABILITIES.md`, `docs/FEATURES.md`, `docs/ROADMAP.md`, `docs/ROADMAP-DETAILS.md`, `CHANGELOG.md`, `docs/BENCHMARKS.md`, feature guides, spec Outcomes and pinned UI screenshots (`742`). | `docs/`, `CHANGELOG.md`, `README.md` | `F8` | `CG-DOCS` |

### Wave G. Evidence-gated breadth and distributed operation

Wave G retains **310 deferred post-release items** and the deferred tail phases
of the narrowed v1 umbrellas. Work moves from Wave G into an active release
only when post-v1 workloads demonstrate concrete demand and the prerequisites in
each spec or in [extension decisions](specs/EXTENSION-DECISIONS.md) are met.

#### Deferred post-release clusters (310 items)

| Cluster | Deferred items | Scope and adoption gate |
|---|---:|---|
| **Distributed operation, security and platform breadth** | 31 | `20`, `28`, `30`, `44`, `65`, `66`, `72`, `74`, `92`, `460`, `463`, `464`, `465`, `466`, `467`, `468`, `785`, `1223`, `1328`–`1334`, `1730`–`1734`, `1764`. Replication phases (`66`, `74`), encryption Phases 2–4 (`65`), audit and erasure (`466`), openCypher/GQL/Bolt (`20`, `465`), WASM local-first (`44`), QBE/notebooks (`28`, `30`), two-way Git remotes (`460`), formal verification (`1223`), ShEx 2.2 / SHACL 1.2 draft boundaries (`465`), TPTP/SMT export (`1734`), X17 tiered-segment server wiring and production S3 adapter (`1764`), and extension-decision pursuits (portable read receipts, executable merge answer contracts, Arrow result batches). |
| **Maritime sensor fusion and Demo 2.2** | 5 | `995`, `997`, `998`, `999`, `1000`. Spatiotemporal kinematic indexing, moving-window retraction, uncertainty scores and Demo 2.2 (gated on item `1000` demonstrating engine demand; sustained writes `996` stay in Wave E). |
| **Virtual graphs and cloud mapping sources** | 4 | `43`, `230`, `233`, `237`. Ontop-class SQL/Parquet/Iceberg virtual-graph pushdown (`43`), PostgreSQL/DuckDB connectors (`230`), cloud object-store Parquet (`237`) and Mappings web UI (`233`). |
| **Post-merge executor, cold-read and alignment backlogs** | 41 | `160`, `241`, `276`, `291`, `292`, `299`, `495`–`497`, `510`, `511`, `513`, `516`, `572`–`574`, `696`, `763`, `852`, `857`, `947`, `949`, `952`, `1066`, `1080`, `1106`, `1128`, `1129`, `1143`, `1154`, `1155`, `1157`, `1165`, `1235`, `1237`, `1239`, `1273`, `1274`, `1321`–`1322`, `1765`. Bounded cross-pipeline exchange (`857`), ripple joins (`947`, `952`), parallel grouping tuning (`1066`), FSST and dense-export cold reads (`160`, `513`, `516`, `572`–`574`, `1273`, `1274`), confirmed pre-merge alignment/small-cost checks (`291`, `292`, `299`, `511`, `696`, `763`, `1143`, `1237`) re-evaluated once the `453` merge settles, key-probe filtered target preflight (`1765`), and minor cursor/oracle follow-ups. |
| **Commit-time incremental views and circuit optimizations** | 21 | `225`, `227`, `340`, `420`, `421`, `422`, `428`, `528`, `530`, `531`, `543`, `544`, `546`, `548`, `904`–`906`, `1294`–`1296`, `1760`. Asynchronous graph views and declassification marks (`420`), synchronous commit-time table and graph views (`421`, `422`), F22 Phase 3 incremental analysis maintenance over F13 plus auto-refresh debounce/backoff/quota and redacted orphaned-UUID listing (`340`), compiled C12b protections (`428`), F13 benchmarks (`225`), disclosure guards in circuits (`227`), shared worker-pool dataset concurrency (`1760`), counted-tree ordered windows (`1294`–`1296`), and witness/path circuit optimizations. |
| **N-ary Datalog, witness persistence and reasoner optimizations** | 33 | `286`, `519`, `522`, `523`, `533`, `554`, `556`, `557`, `839`, `845`, `862`–`864`, `872`, `910`, `937`, `940`–`945`, `981`, `1004`–`1006`, `1108`, `1109`, `1222`, `1226`, `1741`, `1761`, `1763`. Native n-ary Datalog (`839`, `1004`–`1006`, `1108`, `1109`), persisting columnar derivation records with item `9`'s derived layer (`556`), absence-atom negation witnesses (`557`), witness-off Intel recheck (`554`), unbound `why-not` (`286`), Nemo RAM parity (`845`), OWL2Bench(10) (`522`), alternate derived-tier layouts (`862`, `863`), checkpoint early-refusal cleanup (`1761`), layered statistics and Ask `usage_scope` (`1763`), and rule-planner/demand micro-optimizations. |
| **Native OWL 2 DL search, incremental DL, openCAESAR/OML and ROBOT tail** | 72 | `647`, `648`, `663`, `668`–`670`, `683`, `684`, `687`, `688`, `691`, `693`, `712`, `729`–`732`, `768`, `895`, `950`, `951`, `953`–`955`, `975`–`977`, `1010`, `1011`, `1020`, `1028`, `1220`, `1225`, `1259`, `1261`, `1278`, `1289`, `1290`, `1293`, `1301`–`1303`, `1323`, `1327`, `1365`, `1410`, `1451`, `1465`–`1467`, `1475`, `1510`, `1515`, `1516`, `1540`, `1550`–`1552`, `1556`, `1565`, `1576`, `1596`, `1597`, `1625`, `1650`, `1670`, `1705`, `1715`, `1744`, `1745`, `1748`, `1750`. Tableau counting search (`895`), rooted selection proof (`1220`), wine ablations (`1705`), rooted scheduling (`1540`), EL/Horn layout ledger (`1028`), incremental DL/EL reuse (`953`–`955`, `1010`, `1365`, `1596`), openCAESAR OML importer and wrappers (`975`–`977`, `1020`), ROBOT optional flags and benchmark host figures (`687`, `688`, `691`), small disjunctive files (`732`) and ORE outlier tuning. |
| **Heavy Web UI, desktop shell, thesaurus and governance expansion** | 35 | `29`, `31`, `101`, `120`, `141`, `142`, `613`, `615`, `628`, `640`, `641`, `723`, `724`, `737`–`740`, `746`, `769`–`772`, `782`, `783`, `806`–`808`, `821`, `1158`, `1630`, `1655`–`1659`. Standalone desktop shell (`746`), Visual Query Builder Phase 3 (`101`), server graph layouts (`29`), quality timeline (`31`, `120`), Explore 100k-node scaling and GPU tests (`141`, `142`, `737`–`740`), separate discussion store (`769`), bulk edits (`770`, `771`), concept tagger (`628`), SKOS-XL label relations and combined guards (`640`, `641`), watch extensions (`806`–`808`, `821`), store-wide co-editing (`1630`), multi-vocabulary per-branch governance (`1655`–`1659`), and browser E2E CI (`1158`). |
| **AI, multimodal, local models, catalog metadata and extra evaluations** | 15 | `6`, `15`, `26`, `41`, `42`, `100`, `260`, `261`, `264`, `344`, `407`, `526`, `536`, `914`, `1052`. Multimodal PNG/WAV ingestion (`15`), local GPU/ONNX/GGUF runtimes and Candle pooling (`26`, `1052`), multi-audience GraphRAG configurations (`100`), ChatGPT-plan model access (`344`), Croissant catalog export (`526`), provider model/billing catalog (`536`), paid multi-model and GraphRAG eval sweeps (`6`, `260`, `261`, `264`), software-inventory corpus review (`407`), cold CLI schema cache (`914`), and MCP/U04 telemetry coupling (`42`). |
| **Bindings, protocol, linter and path extensions** | 27 | `32`, `33`, `36`, `37`, `47`, `55`, `63`, `69`, `79`, `80`, `444`, `445`, `491`–`493`, `900`, `936`, `1163`, `1182`, `1199`, `1345`, `1377`, `1457`, `1471`, `1736`, `1758`, `1759`. X10 reusable plans across bindings (`32`), per-call binding overhead (`33`, `445`), C23 batched updates and triggers (`36`, `900`), GraphQL Phase 2 (`37`), Rust client breadth (`47`), mTLS/OCSP auth (`63`), gated replays and restricted MCP merges (`1377`, `1457`), broken-branch MCP delete status and standalone tool history auth (`1758`, `1759`), assertion-aware check (`1163`), offline backup licence gates (`1471`), clone job records (`936`), Nushell completions (`55`), ARQ extras (`69`), linter reach (`444`), and F07 path micro-variants (`79`, `80`, `491`–`493`, `1736`). |
| **Deferred comparators, extra demos and CI/build optimizations** | 26 | `290`, `399`, `405`, `500`, `564`, `567`–`569`, `575`–`577`, `601`, `656`, `677`, `762`, `774`, `791`, `792`, `794`–`796`, `1060`, `1078`, `1082`, `1083`, `1243`. External comparator harnesses (Nemo incremental, Konclude realization, Ontop QL, GraphDB/Stardog RL, OWL API justifications, hybrid-core placement), Demos 2.2, 2.3, 2.5, 2.6 and 2.7, remote-CI and Boat hardening tail (`762`), and build/CI optimizations revisited if CI becomes a proven bottleneck. |

#### Deferred tail phases of narrowed v1 umbrellas

Each narrowed umbrella item below delivers its v1 core in Waves D through F and
retains its remaining tail phases in Wave G so no design requirement is lost.

| Umbrella | v1 Core (Waves D–F) | Deferred Tail (Wave G) |
|---|---|---|
| `1754` | Recover genuine >5% algorithmic regressions and unresolved Stage 5 kept-path costs (`expr-order-key` `1318`, eager `SUM` `1099`, eager `minus` `1252`, `optional-chain` `1202`, `optional-count` `1203`, `str-pair-colleague` `1088`, `optional-cond`/`distinct-join` `873`, `path-plus` `1201`, streamed `values-star` `1160`, Stage 5 kept-path `1074`/`1162`, Batch 20B `Vocab::decode_block_with`) in `D10` and re-baseline once post-`453`. | Re-baseline remaining sub-5% and layout-only entries recorded in [item 1754's ledger](#query-costs-in-item-1754) in the Wave G post-release performance pass once `453` settles. |
| `534`, `293` | Recover dense-int BIND regressions and real >5% streaming/sub-0.3 ms overhead ahead of the `453` merge in `D10`. | Complete valid multi-thread and eager confirmation preserving the host and both revisions, confirm any small costs of cursor BIND reuse admission, historical pre-merge commit bisects and 50M slice shortcuts. |
| `453`, `7` | Close remaining X19 gates (`1144`, `1185`, `1187`, `1192`), eager arithmetic `FILTER` heap parity (`453`), X14 full mode removal, conditional merge and EXISTS key-set warm-up (`854`, `1197`) and 12-thread Intel confirmation (`7`) in `D10`. | Bounded cross-pipeline exchange (`857`), ripple joins (`947`, `952`) and parallel grouping tuning (`1066`). |
| `603` | Complete ontology scale and SNOMED CT off-writer classification measurements (`539`, `1497`) and quiet Intel default confirmations (`1605`, `1690`, `1621`) in `D8`/`E9`. | Tableau counting search (`895`), rooted proof (`1220`), wine ablations (`1705`), rooted scheduling (`1540`), root-unit files (`1410`), EL/Horn layout ledger (`1028`) and ORE outlier tail. |
| `457` | Complete Manchester syntax, refactoring, semantic diff, external DL bridge, arbitrary-axiom justifications and read-only schema diagram in `F4`. | OML textual import (`977`), locality modules (`1731`), SSSOM semantic certification (`1733`) and OWL-to-SHACL closed-world compiler (`1330`). |
| `458` | Verified credentialed ingestion, resumable downloads (`1390`), manifest retention (`1391`) and search/OLS4 licence gates (`1470`, `1472`) for Demo 2.4 in `E5`. | Automatic remote mirroring, catalog monitoring, X18 fragment composition, offline copy licence gates (`1471`) and Croissant export (`526`). |
| `459` | Merge requests (`1139`), preview verdicts (`1375`), lint check (`1138`), managed runs graph (`1378`), configurable bounds (`1455`), CLI/MCP/binding controls (`1376`) and UI (`1456`) in `E6`/`F1`/`F5`. | Gated replays (`1377`), graph-restricted MCP merges (`1457`), assertion-aware check (`1163`) and conservativity gates (`1730`). |
| `17` | Parallel passes (`223`), branch views (`427`), inferred views (`221`), provenance (`429`), write-screen verification (`226`) and WS/MCP/bindings/UI (`423`–`426`) in `D7`/`E7`/`F1`/`F5`. | Asynchronous graph views (`420`), commit-time table and graph views (`421`, `422`), compiled C12b protections (`428`) and counted-tree/seeded-path circuit optimizations (`528`, `530`, `531`, `543`, `544`, `546`, `548`, `904`–`906`, `1294`–`1296`). |
| `462` | C33 shape templates, composite agent tools, in-process Python/TS/CLI parity and Demo 2.1 deterministic replay suite in `E4`. | A2A skills and third-party framework adapters (LangChain/LlamaIndex) under `468`. |
| `452`, `1` | Qualify the 6 core benchmark cells on the post-`453` executor (Cells 1, 2, 4, 5, 6 and 12) plus Demos 2.1 and 2.4 across `E1`, `E2`, `E4`, `E8`, `E9` and `F8`. | Benchmark Cells 3, 7–11 and 13–16 and Demos 2.2, 2.3, 2.5, 2.6 and 2.7. |
| `190` | Fix LUBM 10u cache overflow/latency (~2 s to bounded) and `reasoning=auto` dispatch gap over fresh materialization in `D11`. | Equality stage tables and rule index, exhaustive schema-completeness remainder, bounded temporary closure for tiny positive-feedback views, cache size default, and quiet Intel A/B of the specialization tautology filter (recording the outcome in `PERFORMANCE-EXPERIMENTS.md` either way). |
| `52` | Pin rebasing, snapshot text-index restore from backup and concurrent indexed snapshot builds in `F2`. | Expired-state reconstruction, per-quad periods, change feeds per graph and settings history. |
| `27` | Running-query registry and cancel-by-ID in the server and UI in `F5`. | Streaming per-operator live profiler and C18 Phase 6 verified rewrite suggestions. |
| `25` | Rust panic-payload containment (`1212`) and dynamic registered dispatch in `F1`/`F2`. | Foreign callback batching, extra aggregate arities and native Java dispatch beside ARQ. |
| `58` | Publish PyPI, Maven Central and npm artifacts for Linux, macOS and Windows x64/arm64 plus Python async admin coverage in `F7`. | PyPy wheels, free-threaded Python wheels and musl JVM native builds. |
| `60` | Lock v1 HTTP, CLI and core library/binding compatibility checks and verbose version reporting in `F6`. | Extended deprecation signaling and metrics/MCP compatibility harnesses. |
| `140` | Explore map and facets branch selector and month-bucketed date facets in `F5`. | Leiden embedding-map coloring and mobile full-screen facet tab. |
| `935` | One quiet Intel sanity check for control-log idle overhead in `D2`. | Submission, renewal and publication latency sweeps, cost of synchronizing a control-only frame, recovery time at open, resident memory of control state per run and `control.bin` 64 MiB checkpoint threshold tuning. |

### How the waves share capacity

Workstreams in Waves D through F are partitioned along crate and module
boundaries so concurrent batches avoid merge conflicts on shared hot files.
Two workstreams sharing a conflict-exclusion group never run concurrently even
when they have no logical dependency.

#### Parallel execution map

##### Conflict-exclusion groups

* `CG-SPARQL-EXEC`: `crates/sparkles-core/src/sparql/` (`cursor.rs`, `cursor/`, `exec/`, `group/`, `exprcache.rs`, `charged.rs`)
* `CG-CORE-STORE`: `crates/sparkles-core/src/` (`store/`, `vocab/`, `commit.rs`, `check.rs`, `branch.rs`)
* `CG-JOBS-CONTROL`: `crates/sparkles-core/src/` (`jobs.rs`, `control.rs`), `crates/sparkles-runtime/src/` (`jobs/`, `git_sync.rs`)
* `CG-EVIDENCE`: `crates/sparkles-evidence/src/`, `crates/sparkles-core/src/` (`holds.rs`, `evidence/`), `crates/sparkles-runtime/src/evidence/`
* `CG-BACKUP`: `crates/sparkles-backup/src/`, `crates/sparkles-runtime/src/backup/`
* `CG-REASONER-CORE`: `crates/sparkles-reasoner/src/` (`engine/`, `tier/`, `maintain/`, `fixpoint/`, `explain.rs`, `demand.rs`)
* `CG-OWL-CLASSIFY`: `crates/sparkles-owl/src/`, `crates/sparkles-ontology/src/`, `crates/sparkles-http/src/ontology/`
* `CG-INCREMENTAL`: `crates/sparkles-incremental/src/`, `crates/sparkles-core/src/view_contract/`
* `CG-SEARCH-GEO`: `crates/sparkles-text/src/`, `crates/sparkles-geometry/src/`, `crates/sparkles-core/src/` (`text/`, `vector/`, `geo/`, `access/`)
* `CG-ASSIST-MCP`: `crates/sparkles-assist/src/`, `crates/sparkles-mcp/src/`, `crates/sparkles-memory-import/src/`
* `CG-CATALOG-GOV`: `crates/sparkles/src/` (`catalog/`, `gate/`), `crates/sparkles-runtime/src/` (`resources/`, `governance/`), `crates/sparkles-http/src/` (`branches.rs`, `governance.rs`)
* `CG-BINDINGS`: `crates/sparkles-py/`, `crates/sparkles-node/`, `crates/sparkles-ffi/`, `js/`, `jvm/`
* `CG-HTTP-API`: `crates/sparkles-http/src/` (`lib.rs`, `fuseki/`, `dry_run.rs`, `mappings.rs`), `crates/sparkles-openapi/src/`
* `CG-UI-WORKBENCH`: `ui/src/routes/workbench/`, `ui/src/routes/browse/`
* `CG-UI-APP`: `ui/src/routes/query/`, `ui/src/routes/explore/`, `ui/src/routes/admin/`, `ui/src/routes/datasets/`, `ui/src/lib/`
* `CG-CI-SCRIPTS`: `.github/workflows/`, `scripts/`, `mise.toml`, `flake.nix`
* `CG-INTEL-BENCH`: Exclusive quiet Intel benchmark hardware and `docs/benchmarks/` result refreshes
* `CG-RELEASE-GATE`: Installed-artifact multi-dataset restore, Demos 2.1 and 2.4, and Cell 12 verification (`testsuite/`, `scripts/`, `docs/benchmarks/`)
* `CG-DOCS`: Public release documentation, changelog and pinned screenshots (`docs/`, `CHANGELOG.md`, `README.md`)

##### Workstream dependency graph

```mermaid
flowchart TD
    subgraph WaveD["Wave D: Core Contracts, X14 Merge and Baselines"]
        D2["D2: C26 Idle Intel Check"]
        D4["D4: F05 Object Lock CLI + FastCDC/zstd Gate"]
        D6["D6: F23 Intel & Nemo Gates"]
        D7["D7: F13 Write-Screen Check"]
        D9["D9: Quiet-Host F05 A5, Write A/A & Early Stop"]
        D8["D8: OWL Scale & SNOMED Hold-Time Checks"]
        D10["D10: X19 Gates + X14 Merge + Intel Screens"]
        D11["D11: C25 reviewedOnly + Witness + Demand Checks"]
        D1["D1: C27 Event-Time UI, Expiry & Parity"]
        D3["D3: Adaptive Compaction + Cold-Open & C29 Intel"]
    end

    subgraph WaveE["Wave E: Scale, Search, Memory, Governance and Views"]
        E1["E1: Binary Stats + Sustained Writes + Cells 2/6"]
        E2["E2: Auth Hybrid Search + Vector + BM25F + Geo"]
        E3["E3: Ask Grounding/Redirects + Cache + MCP Scope"]
        E4["E4: C33 Agent Controls + Demo 2.1"]
        E5["E5: C30 Catalog + Licence Gates"]
        E6["E6: C31 Merge Requests + Gate Controls"]
        E7["E7: F13 Graph/Branch/Inferred Views + WS"]
        E8["E8: SHACL Rules + Incr Validation + F17 P3"]
        E9["E9: OWL Intel Confirm + Kept Frames + Cold Speed"]
        E10["E10: F16 Derived Layer + sameAs Reps"]
        E11["E11: Serial WAL + X16 Vocab + X17 Tiered Segments"]
        E12["E12: X15 Join Estimation + Factorized Joins"]
    end

    subgraph WaveF["Wave F: Parity, Web UI, Packaging and Release Gate"]
        F3["F3: Git Sync Streaming + Tenant Roots"]
        F4["F4: Workbench Ontology + Thesaurus UI"]
        F2["F2: Graphalytics + SERVICE + Fuseki + History"]
        F5["F5: Web UI Views + Jobs + Forms + Gates"]
        F1["F1: Bindings + MCP Parity"]
        F6["F6: Cgroup Headroom + Defaults + API Compat"]
        F7["F7: PyPI + Maven + npm + Server Releases"]
        F8["F8: Multi-Dataset Restore + Demo 2.4 + Gate"]
        F9["F9: Public Docs + Screenshots + Release Notes"]
    end

    D10 -. "vocab/ serialization" .-> D3
    D10 --> E1
    D3 --> E1
    D9 --> E1
    D10 --> E2
    D3 --> E2
    D10 --> E3
    D1 --> E4
    E2 --> E4
    E3 --> E4
    D4 --> E5
    D8 --> E6
    E5 --> E6
    D11 --> E8
    D8 --> E8
    D8 --> E9
    D11 --> E9
    E8 --> E10
    E1 --> E10
    D3 --> E11
    E1 --> E11
    E10 -. "store/ serialization" .-> E11
    D10 --> E12
    E1 --> E12

    D4 --> F3
    E9 --> F4
    D10 --> F2
    D3 --> F2
    E7 --> F5
    E6 --> F5
    D11 --> F5
    D10 --> F1
    E4 --> F1
    E6 --> F1
    E7 --> F1
    F2 --> F1
    F2 --> F6
    E2 --> F6
    E6 --> F6
    D9 --> F7
    E11 --> F7
    E12 --> F7
    F1 --> F7
    F6 --> F7
    F7 --> F8
    E4 --> F8
    E10 --> F8
    E11 --> F8
    E12 --> F8
    F3 --> F8
    F4 --> F8
    F5 --> F8
    F8 --> F9
```

##### Conflict-free execution batches

| Batch | Wave focus | Concurrent workstreams | Disjoint module boundaries |
|---|---|---|---|
| **Batch 1** | Wave D backup CLI, chunking gate & quiet-host checks (5 workstreams) | `D2`, `D4`, `D6`, `D7`, `D9` | `D4` Object Lock CLI and FastCDC/zstd gate run concurrently; `D2`, `D6`, `D7` and `D9` serialize quiet Intel and write-screen verifications on the benchmark host. |
| **Batch 2** | Wave D core, X14 merge and scale checks (3 workstreams) | `D10`, `D8`, `D11` | `D10` SPARQL/vocab mode removal and Intel screens, `D8` ontology/SNOMED scale measurements, `D11` C25 `reviewedOnly`, witness accounting and demand Intel checks (benchmark-host runs serialize via `CG-INTEL-BENCH`). |
| **Batch 3** | Wave D close and Wave E start (7 workstreams) | `D1`, `D3`, `E3`, `E5`, `E7`, `E8`, `E9` | `D1` C27 UI/expiry/parity, `D3` adaptive compaction and cold-open/C29 Intel checks, `E3` assist/MCP, `E5` catalog/resources, `E7` incremental/HTTP live, `E8` reasoner/SHACL incremental, `E9` OWL/ontology/HTTP ontology. Zero code overlap. |
| **Batch 4** | Wave E core and early Wave F (5 workstreams) | `E1`, `E2`, `E6`, `F3`, `F4` | `E1` stats/store/commit, `E2` text/geometry/vector/geo/CLI, `E6` gate/HTTP governance, `F3` git sync/ROBOT CLI, `F4` workbench/browse UI and OWL Manchester/transform. Zero overlap. |
| **Batch 5** | Wave E scale/join and Wave F server/UI (5 workstreams) | `E4`, `E10`, `E12`, `F2`, `F5` | `E4` memory-import/MCP memory/Demo 2.1, `E10` reasoner derived layer/sameAs, `E12` X15 join estimation/factorized joins, `F2` graph/mapping/SERVICE/Fuseki/history, `F5` query/explore/admin UI and SHACL forms. Zero overlap. |
| **Batch 6** | Wave E storage scale, Wave F bindings and API freeze (3 workstreams) | `E11`, `F1`, `F6` | `E11` serial WAL recovery, X16 partitioned vocabularies and X17 tiered hot/cold segments, `F1` Python/Node/JVM/FFI bindings and MCP tools, `F6` runtime startup/settings/memory, OpenAPI and compatibility scripts. Zero overlap. |
| **Batch 7** | Wave F release packaging (1 workstream) | `F7` | Publish-ready PyPI, Maven Central, npm and server binary/container candidates verified against the manylinux_2_28 glibc floor and static musl checks. |
| **Batch 8** | Wave F installed-artifact exit gate (1 workstream) | `F8` | Multi-dataset restore on installed artifacts with branches, C25 evidence, paused C26 jobs, search indexes and changed grants, plus Demos 2.1 and 2.4 and Cell 12. |
| **Batch 9** | Documentation and release refresh (1 workstream) | `F9` | Final refresh of capability matrix, feature guides, roadmap, changelog, benchmark reports and `742` screenshots. |

The release critical path spans eight engineering batches to exit sign-off
(`D10` -> `D3` -> `E1` -> `E10` -> `E11` -> `F7` -> `F8`, alongside
`D10` -> `D3` -> `E2` -> `E4` -> `F1` -> `F7` -> `F8`), followed by `F9` for
final documentation. Reasoning (`D11` -> `E8` -> `E10`), governance
(`D8` -> `E6` -> `F5`/`F1`), evidence/time (`D1` -> `E4`),
incremental views (`E7` -> `F5`/`F1`), join estimation (`D10` -> `E1` -> `E12`)
and the ontology workbench (`D8` -> `E9` -> `F4`) all converge on `F7` or `F8`.

Run both timing arms on the same quiet Intel host. Retain raw records outside
compiler targets and run screens of the same commit one at a time.

### Production readiness

The delivered `manylinux_2_28` glibc floor and static musl symbol checks supply
the installed-artifact checklist for 58 and 59 (`F7`). F05 verifies exact
restore and retained generations (`D4`, `F8`), and 65 covers post-release
encryption and key workflows in Wave G. Startup already binds before opening
datasets, reports degraded auxiliary-index state and publishes WAL replay
progress under C01.

### Sequencing

- Item 14 (`D3`) and quiet Intel confirmations for 1490 and Format 6 (`E11`) precede switching the default writer to Format 6 under 455 (`E11`). X18 composition (Wave G) depends on 455 (`E11`) and the catalog in 458 (`E5`).
- With 223 and 427 landed in `E7`, asynchronous graph views in 420 (Wave G) and commit-time table views in 421 (Wave G) precede commit-time graph views in 422 (Wave G), and 837 (`D6`) alongside landed 958 (`E8`) precedes the deferred rules portion of 999 (Wave G).
- With 462 core landed in `E4`, post-release framework adapters and A2A skills in 468, report configurations in 100, JSON query languages in 72 and model access in 344 follow their own spec dependencies in Wave G.

### Native DL acceptance

For v1, native classification (`D8`, `E9`) completes the remaining ontology scale
and SNOMED CT off-writer classification hold-time measurements (`539`, `1497`)
and quiet Intel confirmations for counting, rooted and Horn-with-individuals
defaults (`1605`, `1690`, `1621`), keeping native DL explicitly bounded with
strict refusal alongside the external DL bridge in 457. Full Phase 8 global
proof (1220), counted wine ablations (1705), rooted scheduling cases (1540),
tableau counting search (895) and the ORE comparison sweep against Konclude
remain explicitly deferred to Wave G.

The benchmark reports hold the [held-out DL baseline](benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set)
and the [incremental classification confirmation](benchmarks/el-classification/RESULTS.md#atlas-confirmation).
The F24 spec records the [split-arm comparison and its bounds](specs/F24-owl-classification/SPEC.md#item-1075-binary-splitting-over-disjunctive-equalities-of-constants).

### Acceptance by milestone

| Milestone | Acceptance |
|---|---|
| Executor baseline (`D10`) | Pass the delivered X06/X14 regression gates, recover the >5% algorithmic regressions and unresolved Stage 5 kept-path costs in items 293, 534 and 1754, and pass spec correctness and durability tests. Every query stays under the 5% slowdown threshold on a quiet Intel host at 12 threads, and queries below 0.3 ms pass the Intel regression gate. |
| Classification (`D8`, `E9`) | Complete the LUBM-1000/OBO ontology read scale and SNOMED CT off-writer hold-time measurements (539, 1497) and pass quiet Intel confirmations for default counting, rooted and Horn-with-individuals routes (1605, 1690, 1621, Cell 1) with honest completeness and strict refusal. Full Phase 8 global proof (1220) and DL tableau search (895) stay in Wave G. |
| Trusted sources and analyses (`D1`, `E4`, `E5`) | Preserve source identity, authorized revisions and valid and known times. Recompute maintained analyses (Phases 1–2) after input changes, withdrawals and permission changes. Preserve grants and pause external effects across restore. |
| Release (`F6`, `F7`, `F8`) | Pass v1 adopted scope, installed-artifact compatibility, multi-dataset recovery, Demos 2.1 and 2.4 and the 6 core benchmark cells. Retain evidence and explicit recovery items for accepted benchmark costs. |
| Replicas (Wave G) | Verify exact primary identity, bounded lag, restore and bootstrap before enabling synchronous acknowledgement and fenced failover. |

## Demo portfolio

Demos 2.1 and 2.4 are the v1 delivery demos (qualified in `E4` and `F8`), while
Demos 2.2, 2.3, 2.5, 2.6 and 2.7 are deferred to Wave G. Each demo uses
deterministic replay with pinned inputs and expected answers, roles with
different grants, a late correction or withdrawal, and a one-command local run.
An approved model-backed run can exercise extraction separately. Application adapters
own domain rules and prompts, while the numbered items own shared primitives.

### Pre-release fixtures

Wave E ships the reference workflow (Demo 2.1) over item 462's v1 core and the
C25, A01, F22 and C27 interfaces (`D1`, `E4`). Use application wrappers for episode
and timeline reads, reviewed stored updates and migration receipts. Use
explicitly authored SHACL guards and keep the generic APIs in items 1330–1332
and broader ecosystem work under 468 in Wave G. Grounding and caching follow-ups
in 263, 503 and 593 land in `E3`, while broader evaluation sweeps in 6 remain in
Wave G.

For Wave F's Demo 2.4, use versioned stored queries, C30 catalog licence locks
(`E5`) and C31 merge requests (`E6`). Structural document trees (1329), governed
metric routing (1328) and pre-parsed import contracts (1333) remain in Wave G.

Use existing authorized F14 projections for engine Graphalytics runs (`F2`) and a
pinned edge manifest for any post-release read-only property-graph comparison.
Item 1334 owns the optional server export and Wave G property-graph integration.

### Demo 2.1 Agent Memory & Reviewed Ontology Evolution (Wave E, `E4`)

Replay 200 project episodes over 12 releases, 20 late or corrected instructions, a
withdrawal, 30 schema changes and a hidden same-name project. Check known time against
valid time, citations, stable replay IDs, protected rejection of an incomplete or
inconsistent proposal and unchanged historical answers after discarding a scratch
branch.

Use C25 claims and source spans, C27 time, A01 shared entity resolution, 462 typed tools and F22 Phase 1–2
invalidation. Use 459 gate suites and 457/603 classifier status.
Replay guarded publication with the pre-release wrappers, versioned migration
receipts and authored closed-world guards. Qualify permission filtering before
top-k (`1031`) and complete, partial or fallback reporting across surfaces.

### Demo 2.2 Maritime Sensor/Track Fusion (Wave G)

Replay public AIS and seeded radar and camera tracks, starting at 10k observations and
scaling to 10M. Check crossing tracks, clock skew, duplicates, delayed events and
correction of a false join. Report association accuracy, lookup p99, expiry memory and
catch-up lag.

Use GeoSPARQL 24, source provenance, C27, reviewed identity, diff and SSE. Item 996
(Wave E) owns sustained small writes, while Wave G items 995, 997, 998, 999 and
467 own spatiotemporal indexing, watermarks and retraction, uncertain
associations and broker delivery. Item 1000 owns the workload and demonstrates
demand for 995 and 997–999.

### Demo 2.3 Supply Chain & Defensive Threat Monitoring (Wave G)

Use a synthetic 10k-product BOM with EPCIS events and a 100k-component CycloneDX fixture
with a pinned OSV snapshot. Replay withdrawn advisories, diamond and cyclic dependencies
and a vendor-only source. Check affected deployments against a component-version oracle
and test path witnesses, latency and grants.

Use F22/340 and 17 for invalidation, F18 explanations and 836 for witnesses, and 459 for
protected checks. Engine-native temporal path and impact extensions under
F26/F27 and purpose-limited audit and broker delivery checks under 466 and 467
remain in Wave G.

### Demo 2.4 Public Health Outbreak Surveillance (Wave F, `F8`)

Use synthetic Synthea FHIR case records and fictional county polygons alongside
published aggregate counts and pinned MONDO or IDO. Replay a late correction and a case
definition change. Verify authorized aggregates, suppressed cells, import versions and
policy across queries, explanations and generated answers.

Use 458 import and licence locks (`E5`), 603 classifier checks and the ELK
incremental parity oracle, 459 migration receipts (`E6`), C29 aggregate
disclosure tests and fixture-defined metric grain. Use item 1733 for post-release
semantic crosswalk certification and item 466 for post-release policy and audit
extensions. Use C27, GeoSPARQL and maintained views for reporting cutoffs.

### Demo 2.5 Codebase & Architecture Memory (Wave G)

Compare a pinned Sparkles checkout and a second public Rust repository with build
metadata, symbol edges and ADRs. Replay scripted renames and moves. Check cited files
and symbols, dependency answers and invalidation of stale briefs.

Use manifest-backed selectors, a pinned edge fixture, existing SHACL checks and Git
revision identity. Use application-generated briefs and item 340 for invalidation. Keep
language parsers in adapters.

### Demo 2.6 Financial & Regulatory Lineage (Wave G)

Replay SEC company facts and GLEIF identifier and parent changes for 30 issuers. Check
amount, unit, period, filing availability and corporate parent at close after a
restatement or identity correction. Include a read-only FinBench panel.

Use fixture-defined grain and allocation with versioned stored queries, item 43 for a
bounded virtual SQL arm and 459/1733 for crosswalk review. Check exact decimals,
C25 evidence, C27 time and existing grants after restore. Item 466 covers later audit export.

### Demo 2.7 Scientific Literature Evidence Synthesis (Wave G)

Pin 1,000 open-license Europe PMC articles and a small GO annotation corpus. Replay a
conflicting source and a withdrawal. Score passage support, relation semantics,
independent evidence, contradiction and abstention at equal token budgets.

Use 340 for invalidation and manifest-backed passage identity. Items 1731 and 1732 can
add import-pinned locality modules and offline certificates in Wave G. Use
ECO/RO/GO/ChEBI links, hybrid retrieval and hypothesis branches.

## Open Knowledge Graphs catalog and comparators

Use the [Open Knowledge Graphs catalog](https://github.com/SteveHedden/open-knowledge-graphs)
to discover candidates, then pin upstream releases and verify their licences and
supported scope. Preserve distinct Wikidata IDs for identically named resources.

| Candidate | Evaluation scope |
|---|---|
| TrustGraph, Ontofelia, ndoli and SEAM | Compare ontology-aware memory, identity, provenance and reviewed replay with the same fixtures as Graphiti, Zep, Mem0 and Cognee. Admit only reproducible configurations. |
| RDFox, MillenniumDB, QuitStore, Raphtory, Strabon and LadybugDB | Exercise mutable reasoning, Wikidata SPARQL, Git/RDF history, temporal graph algorithms, historical spatial joins and embedded startup respectively. Pin LadybugDB independently of Kùzu. |
| FalkorDB, Neptune, Ontop, RMLMapper, RMLStreamer, pySHACL and RDF4J | Qualify the named Graphiti backend and enterprise graph arms separately. Compare virtual and materialized mappings, streaming ingest and normalized fresh validation only where semantics match. |
| Protégé, WebProtégé, ROBOT, VocBench, Skosmos, WebVOWL, Reactodia, Zazuko Graph Explorer and SKOS Play! | Use reference authoring or visualization tasks for import revisions, protected review, taxonomy diffs and commit-pinned exploration. |
| PROV-O, OWL-Time, SKOS, DCAT, SHACL, SOSA/SSN, GeoSPARQL and QUDT | Pin source and time vocabulary, shapes, sensor and unit vocabularies with the AIS inputs. Check import closure, unit and coordinate normalization and source identity. |
| EPCIS/GS1 CBV, GoodRelations, STIX, MONDO, IDO, FHIR, LOINC, ICD-11, SNOMED CT, GO, ChEBI, ECO, RO, FIBO, DOAP, Wikidata and R2RML/RML | Use the matched demo sources and mappings. Pin publisher releases and permit licensed terms only through operator-supplied packs under their applicable terms. |

Items 458 and 462 can apply the catalog's four-tool MCP pattern through existing
Sparkles interfaces. Use `okg_get_catalog_info`, `okg_search`,
`okg_search_ontologies` and `okg_search_software` as the reference pattern for
catalog metadata, bounded search and typed discovery. Return pinned source and
release IDs, import digests, review state, curated or inferred status and ranked
match reasons before proposal writes. Require structural support for suggested
alignments and route semantic claims to item 1733.

Use a verifiable generation manifest with pinned source revisions, retrieval and
publication timestamps, licences, and hashes of published RDF, JSON and MCP-facing
artifacts. Stage, validate shape and projection parity, then promote by pointer. A
rollback selects a previously verified manifest. Item 458 owns the catalog integration
with the delivered local publication path in C32, C26 owns job delivery, F22 owns
input identity, and F05 retained-history restore verifies restored generations and pins. C27 retains fact
validity and first-availability semantics.

## Benchmark and comparison plan

Six core benchmark cells qualify for v1 on the post-`453` executor: **Cell 1**
(`E9`), **Cell 2** (`E1`), **Cell 4** (`E2`), **Cell 5** (`E8`), **Cell 6**
(`E1`, `F8`) and **Cell 12** (`F8`). Cells 3, 7–11 and 13–16 are deferred to
Wave G so external comparator harnesses do not block release. Publish full
response, coverage and resource costs together. Each run records edition,
executable and input hashes, configuration, matching semantics, supported
queries, synchronization, affinity, memory limits and cold or warm state. Check
results and refusals before ranking. Separate load, preparation, computation,
full consumption and recovery. Report distributions and retain raw runs and
losing cells under the [benchmark rules](BENCHMARKING.md). Model-backed
comparisons follow the repository's approval and spending cap and keep model,
corpus and budget matched.

| Cell | Workload and comparator | Qualification and delivery |
|---|---|---|
| Cell 1 *(v1 core, `E9`)* | ORE/GO/ChEBI classification against ELK, with held-out DL against Konclude and HermiT. | The 300-case ELK incremental parity oracle and baseline are recorded; `E9` runs quiet Intel default-route confirmations under `603` (`1605`, `1690`, `1621`), while deeper incremental EL/DL tuning (`955`) moves to Wave G. |
| Cell 2 *(v1 core, `E1`)* | WDBench, BSBM and Wikidata Scaling against QLever, MillenniumDB and Virtuoso Open Source. | `E1` qualifies matched full responses on the post-`453` executor with binary statistics (`700`). Report failures, RDF term identity, load and index size, and per-family tail latency. |
| Cell 3 *(Wave G)* | Geographica 2 against Jena, QLever, Virtuoso, GraphDB and Strabon. | Deferred to Wave G. Match CRS, axis order, units, predicates and geodesic semantics under 24, reporting boundary cases, unsupported cells, index cost and latency. |
| Cell 4 *(v1 core, `E2`)* | Big-ANN YFCC-10M filtered ANN with a separate ACL-aware hybrid arm against Qdrant, pgvector with ParadeDB, and LanceDB. | `E2` qualifies exact authorized top-k under `34`, `82`, `50`, `75`, `1030` and `1031` with zero disallowed outputs. Match distance, recall, selectivity and concurrency, and report fill, update lag and memory. |
| Cell 5 *(v1 core, `E8`)* | Incremental SHACL at 100M quads against GraphDB, RDF4J, Jena and pySHACL. | `E8` verifies admission and normalized reports against fresh validation under `78` and measures incremental tails at equal durability for deletes, broad shapes and SPARQL constraints. |
| Cell 6 *(v1 core, `E1`, `F8`)* | LDBC SPB SF1 durable mixed load and recovery against GraphDB, Virtuoso and RDFox. | `E1` qualifies baseline writes and mixed load (`996`, `600`, `448`, `170`) and `F8` qualifies single-node restore on installed artifacts. Replica recovery moves to Wave G (`66`). |
| Cell 7 *(Wave G)* | LongMemEval temporal/update and Demo 2.1 withdrawal replay against Graphiti, Zep, Mem0, Cognee and TrustGraph. | Deferred to Wave G (`E4` qualifies deterministic Demo 2.1 replay without external comparator harnesses). |
| Cell 8 *(Wave G)* | LDBC Graphalytics at two sizes and a read-only FinBench panel in Demo 2.6. | Deferred to Wave G (`F2` closes Sparkles' own F14 Graphalytics harness under `8`). |
| Cell 9 *(Wave G)* | Text2KGBench extraction with OWL and SHACL guardrails. | Deferred to Wave G. Compare guarded and unguarded accuracy, violations, refusals and provenance with matched model, schema, prompts and budget. |
| Cell 10 *(Wave G)* | RDF 1.2 reification and Wikidata statements, qualifiers and references against QLever, GraphDB, Oxigraph, Jena and Blazegraph. | Deferred to Wave G. Pin a statement-heavy slice and check RDF identity, answer parity, storage amplification and provenance query latency. |
| Cell 11 *(Wave G)* | Versioned graph branching and time travel against Fluree, TerminusDB, QuitStore and Dolt. | Deferred to Wave G. Exercise history, branching, merges, rollback and `460` remotes with matched durability and public Fluree documentation. |
| Cell 12 *(v1 core, `F8`)* | Embedded deployment and cold startup against Oxigraph, Kùzu, LadybugDB, CozoDB, DuckDB and SQLite. | `F8` tests embedded and server paths separately on installed `F7` artifacts, reporting first checked query, durable write, package size, RSS and setup steps. |
| Cell 13 *(Wave G)* | Fine-grained ACL overhead and formal leak-resistance cases against Stardog, GraphDB, Fluree and PostgreSQL row-level security. | Deferred to Wave G alongside `466` audit and policy extensions. |
| Cell 14 *(Wave G)* | QALD-10 and LC-QuAD 2.0 ontology-grounded Ask against prompt-only GraphRAG and CypherQA. | Deferred to Wave G alongside `6` multi-model evaluation sweeps. |
| Cell 15 *(Wave G)* | CityBench and CSRBench streams and incremental views against Memgraph, RDFox and Materialize. | Deferred to Wave G alongside `225`, `421` and `467`. |
| Cell 16 *(Wave G)* | RepoBench-R and SWE-bench-lite codebase retrieval against vector RAG, Zoekt and SQLite-backed retrieval. | Deferred to Wave G alongside Demo 2.5. |

## Tracks and decisions

Seven tracks run through the tiers. Dependencies apply to the named remaining phases,
not to every extension in a spec or to phases that have already shipped.

| Track | Open items | Specs |
|---|---|---|
| **Performance** | 1 refreshes the evidence while 7 addresses its remaining gates. Write-path work goes before item 421. | X06, X08 Phase 2, X09 Phase 4, X07 |
| **Graph features** | 8 closes algorithm surfaces and acceptance. | F14, C22, F13 |
| **Reasoning** | Item 9 retains durable block-file derived storage and general concurrent scheduling after E10's bounded layer landed, while item 19 Phase 3 and item 958 have landed in E8. F18 Phase 3 supported visibility is available while 558 closes allocator-exact witness accounting, and item 456 completes the reasoner core through items 836, 837 and 839. | F16, F17, F13, F18, F23 |
| **Engine architecture** | 453 unifies the executors under the delivered X06/X14 regression gates, with 293, 534, 1195 and 1754 remaining before the merge. Items 454 (`E12`) and 455 (`E11`) have landed their core implementations and await quiet Intel timing gates, with Format 6 default switching and server tier wiring following item 14. | X14, X15, X16, X17, X05 |
| **Ontology and data platform** | Items 457–460 index remaining workbench, catalog, merge and Git remotes work. Item 71 provides the axiom model, and C32 records the delivered local publishing scope. | F21, F24, U12, C30, X18, C31, F25, C32 |
| **Agent platform** | 462 core (shape templates, composite tools, in-process memory APIs and Demo 2.1 replay) has landed in `E4`, while framework adapters and A2A skills remain deferred under item 468 in Wave G. | C33, C11, C17, C18 |
| **Evidence and maintained analyses** | C25 evidence, A01 shared entity resolution and F22 Phase 1 and core Phase 2 maintained analyses over C26 are available. Item 341 adds valid-time UI, expiry integration and binding parity, item 901 adds the remaining CLI, UI and MCP workflows, and item 340 Phase 3 later adds incremental maintenance over item 17 in Wave G. | C25, C26, A01, F22, C27, C22b |

The diagram shows dependencies between the remaining phases.

```mermaid
flowchart TD
    G["452 · Benchmark gates"] --> XM["453 · Executor merge"]
    I7["7 · Batch execution and spill"] --> XM
    XM --> JA["454 · Join algorithms and estimation (E12)"]
    I14["14 · Compaction and progress"] --> SC["455 · Storage consolidation & X17 tiers (E11)"]
    I9["9 · Materialization at scale"] --> RC["456 · F23 reasoner core"]
    RC --> IM["837 · Stratified maintenance gates"]
    IM --> IA["463 · Incremental algorithm results"]
    I71["71 · OWL 2 ontology API"] --> OC["603 · F24 OWL classification"]
    I71 --> WB["457 · U12 ontology workbench"]
    OC --> WB
    CA["458 · C30 resource catalog"] --> CK["459 · C31 checks and protected merges"]
    CA --> FR["458 · X18 fragment composition"]
    SC --> FR
    I66["66 · Replication"] --> GR["460 · F25 git remotes"]
    I341["341 · Valid time UI & expiry"] --> AP["462 · C33 agent platform controls"]
```

The following dependencies describe the remaining phase contracts. Independent work can
proceed in parallel, including full recomputation of maintained analyses before later
incremental execution exists.

```mermaid
flowchart TD
    I17["17 · Incremental views"] --> A["340 · F22 Phase 3 incremental analyses"]
    W["Write-path competitive work"] --> L8["421 · Commit-time table views"]
    L7["420 · Asynchronous graph views"] --> L9["422 · Commit-time graph views"]
    L8 --> L9
    D["66 · Replicas and recovery"] --> S["66 · Synchronous replication and fenced failover"]
```

Item 226 is the follow-up to measure on forge and reduce the commit-path cost of the change ring that views, live queries and GraphRAG automatic refresh circuits now incur while attached. The remaining item 17 parts in Stage B and Stage C are listed in the
[table of its parts](#parts-of-item-17).

Item 100 Phase 1's report configurations and item 341's validity profile can proceed
independently. Item 100 Phase 2 uses C26 durable jobs and item 340 for durable refresh, without holding up
existing GraphRAG refresh. Items 58 to 60 prepare the release, and item 65's new
encrypted formats use the existing X12 format registry and compatibility window.

Use free capacity for independent completion phases and application acceptance work.
Item 14's adaptive compaction policy uses sustained-write measurements from item 1;
shared operation progress can proceed independently. Measurements select necessary
execution improvements, while feature order follows the delivery milestones above.

## Completion paths for partially complete specs

The [spec index](specs/README.md) links Outcomes. The table below gives exit
conditions for the adopted partial scopes.
The linked Outcome distinguishes remaining implementation from historical omissions
that later shipped. Each exit condition includes the spec's applicable acceptance,
conformance, access-control, recovery and measured performance gates. Finishing code
without its required validation does not complete that scope.

Complete means the accepted contract is delivered. Optional extensions need an explicit
scope decision, and rejected experiments retain their measured rejection rather than
becoming implementation requirements. A benchmark loss alone does not prevent completion
when the bounded work has improved the material gaps and recorded accepted close cases
and deferrals. Any accepted slowdown keeps its named follow-up under the engineering rules.

| Spec | Remaining items | Exit condition |
|---|---|---|
| [C03](specs/C03-graphql/SPEC.md#outcome) | 37 *(Wave G)* | Complete Phase 2's seeded execution, bounded per-parent windows, nested connections, UI/schema editing and persisted-query controls with differential and visibility tests in Wave G. Subscriptions stay deferred until a workload asks for them, and mutations stay under item 465. |
| [C06](specs/C06-clone-to-sandbox.md#outcome) | 45, 401 | Remote and archive clones preserve a chosen branch/commit's data, stored blank identities, prefixes and configuration while creating correct new lineage. Interrupted, corrupt or cancelled transfers publish no destination. Item 401 carries validation, stored queries and paused view definitions into in-memory clones. |
| [C15](specs/C15-write-previews.md#outcome) | 49, 642 | Complete local `load`, `patch` and `infer` previews, remote CLI admission, general `If-Match` commit preconditions across unscoped editing forms and SPARQL Update, read-only server checks and bounded bulk previews while preserving branch and head verification. |
| [C17](specs/C17-agent-memory.md#outcome) | — | Pre-limit inferred-graph exclusion (`1031`) has landed; server model calls use the successor C18 contract. |
| [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md#outcome) | 6, 15, 27 tail, 914 *(Wave G)* | Redirect/alias linking (`263`, `593`), prompt-cache billing and diagnostics (`503`), structured page grounding (`717`) and pinned disclosure footprints (`718`) have landed in Wave E. Broader multi-model evaluation (`6`), multimodal ingestion (`15`), verified rewrites (`27` tail) and cold CLI schema caches (`914`) follow in Wave G. |
| [C25](specs/C25-evidence-and-assessments.md#outcome) | 341 *(v1)*; 340 *(Wave G)* | Integrate C27 expiry fencing with F22 invalidation (`D1`) over the delivered C25 records, A01 entity resolution and F22 Phase 1 and core Phase 2 analyses; Phase 3 incremental analyses (`340`) follow in Wave G. |
| [C27](specs/C27-valid-time-profiles.md#outcome) | 341 | Add event-time UI controls (`A11`), C26 expiry fencing with F22 invalidation (`A12`–`A14`) and `evidence.project_validity` binding parity on top of `POST /{ds}/temporal/select` and `temporal` settings. |
| [C21](specs/C21-outbound-notifications.md#outcome) | 785 *(Wave G)* | Add schema bounds and the last two events (`repository.refresh.failed` and `backup.overdue` for a new policy whose scheduled runs never start) in Wave G, retaining the existing retry, outbound, secret, disabled-channel and backup-failure guarantees. |
| [C22](specs/C22-graph-rag-community-summaries.md#outcome) | 100, 260, 261, 264 *(Wave G)* | Global-question routing (`262`) has landed in Wave E. Person-checked and broader-corpus evaluations (`260`, `261`), schema property-order tests (`264`) and multi-audience report configurations (`100`) follow in Wave G. |
| [F03](specs/F03-full-text-search/SPEC.md#outcome) | 1345 *(Wave G)* | Multi-field BM25F entity documents (`35`), CJK/Thai/Fuseki analyzers (`250`, `251`) and restricted-view scoring (`50`, `75`) have landed in Wave E. Online configuration write-latency measurement (`1345`) follows in Wave G. |
| [F04](specs/F04-vector-search.md#outcome) | 1, 452 *(Cell 4)*; 464 *(Wave G)* | CLI `--quantization`, vector result caching, catch-up bounds and f16 recall checks (`34`, `82`) have landed in Wave E. Cell 4 ACL-aware 1M-vector benchmark qualification tracks with `1`/`452`, and deeper search extensions (`464`) follow in Wave G. |
| [F05](specs/F05-snapshot-repositories/SPEC.md#outcome) | 401, 1336, 1755 *(v1)*; 65 *(Wave G)* | Expose CLI/HTTP operator commands for shadowed Object Lock `ProtectedVersions` recovery (`1336`, `D4`), run the F11 §6.4 / A11 10.5M-quad FastCDC default and reserved repository-zstd measurement gate (`1755`, `D4`), and carry paused view definitions into in-memory clones (`401`, `F2`). Later encryption workflows follow under 65 in Wave G. |
| [F06](specs/F06-snapshots-and-point-in-time.md#outcome) | 52 *(v1 core + Wave G tail)* | Complete pin rebasing, snapshot text-index restore from backup and concurrent indexed snapshot builds for v1 (`F2`). Per-quad periods, graph feeds, expired-state reconstruction and settings history follow in Wave G. |
| [F07](specs/F07-path-search.md#outcome) | 276, 491–493, 1736 *(Wave G)* | Core path search is available for v1; confirmed codegen micro-cost checks (276) and pair-search/tie/fair-budget variants (491–493, 1736) follow in Wave G. |
| [F09](specs/F09-branches-and-merges.md#outcome) | 45 | Complete relink from the remote CLI and remote/archive cloning (`F2`). Compare relink identities and clone contents with offline operations, including chosen commits, lineage, cancellation and corrupt-transfer refusal. |
| [F10](specs/F10-replication.md#13-replication-and-high-availability-design) | 66, 74 *(Wave G)* | Complete Phase 2a VM and Intel benchmark verification, then deliver Phases 2b and 3 for branch families, archiving, synchronous quorum and failover in Wave G. Item 74 covers multi-transaction patches, mapped blank nodes and patch logs. |
| [F11](specs/F11-encryption-at-rest.md#outcome) | 58, 59, 1755 *(v1)*; 65 *(Wave G)* | Standard builds include repository encryption with protected keys on Linux and macOS and offer opt-in FastCDC while default enablement awaits the F11 §6.4 / A11 10.5M-quad upload-byte measurement (`1755`, `D4`). Key workflows, write-only age-recipient repositories, live-file encryption and derived-index encryption follow under 65 in Wave G. |
| [F13](specs/F13-incremental-views-and-provenance.md#outcome) | 17, 226, 424–426 *(v1)*; 225, 227, 420, 421, 422, 428, 528, 530, 531, 543, 544, 546, 548, 904–906, 1294–1296, 1760 *(Wave G)* | Asynchronous table, branch and inferred views, `view.json` format 3 (branch selection, `keepCommits` and provenance), WebSocket live queries, parallel worker pool and view provenance (`423`, `223`, `427`, `221`, `429`) have landed in Wave E. MCP/Node/JVM/UI surfaces (`424`–`426` in `F1`/`F5`) and write-screen verification (`226`) remain for v1; asynchronous graph views (`420`), synchronous commit-time views (`421`, `422`), compiled C12b protections (`428`) and circuit micro-optimizations follow in Wave G. |
| [F14](specs/F14-graph-algorithms.md#outcome) | 8 *(v1)*; 79, 80, 463 *(Wave G)* | Finish Graphalytics acceptance, completion, background progress and shared snapshot stats across bindings (`F2`, `F1`). Weighted-betweenness extensions (79, 80) and new algorithm families (463) remain in Wave G. |
| [F16](specs/F16-materialization-at-scale.md#outcome) | 9 *(remaining durable storage)*; 941–943, 1763 *(Wave G)* | Separate derived-fact layer (`derived-<seq>.bin` v1), canonical `owl:sameAs` representatives, incremental equality maintenance and immediate propagation for positive single-atom relabeling rules have landed in `E10`. Durable block-file derived storage, generation remapping, query presentation modes and general concurrent scheduling remain open under `9`; post-836/837 micro-timing sweeps (`941`–`943`) and layered statistics follow-ups (`1763`) follow in Wave G. |
| [F17](specs/F17-query-time-reasoning.md#outcome) | 190 (v1 core), 913, 986 *(v1)*; 910 *(Wave G)* | Phase 3 F13-maintained demand tables and `why` provenance (`19`) have landed in `E8`. Confirm quiet Intel LUBM 10u demand latency and `auto` dispatch (`190`), and add query-page helpers (`986`) and binding parity (`913`) in `F1`/`F5`. Per-pattern `auto` selection (`910`) follows in Wave G. |
| [F18](specs/F18-explanations-and-entailment-diffs.md#outcome) | 18, 285, 558, 836 *(v1)*; 286, 556, 557 *(Wave G)* | Replace the conservative C25 evidence read-contract `reviewedOnly` fallback over materialized inferences (`18`, `D11`), finish allocator-exact witness accounting (`558`), confirm quiet Intel/Nemo parity for `836`'s derivation records (`D6`) and add result-cell `Why?` actions (`285`, `F5`). Storing derivation records with the derived layer (`556`), absence-atom negation witnesses (`557`) and unbound why-not (`286`) follow in Wave G. |
| [F21](specs/F21-ontology-api.md#outcome) | 457 (v1 core), 539 *(v1)*; 977 *(Wave G)* | `imports=fetch` across all ontology reads (`559`) has landed in `E9`. Run LUBM-1000 and large OBO A7 scale measurements (`539`) and finish Manchester syntax and refactoring (`457` core in `F4`). OML textual import (`977`) follows in Wave G. |
| [F22](specs/F22-analysis-lifecycle.md#outcome) | 341, 901 *(v1)*; 340 *(Wave G)* | Phase 1 and the core Phase 2 C26 publication and invalidation path (`KIND_ANALYSIS`) are complete under `899`; remaining Phase 2 C27 timers (`341`, `D1`) and CLI/UI/MCP job workflows (`901`, `F1`/`F5`) remain open in v1, while Phase 3 incremental analysis maintenance over item 17, configurable auto-refresh debounce/backoff/quotas and redacted list entries for orphaned private analysis UUIDs follow in Wave G under `340`. |
| [F24](specs/F24-owl-classification/SPEC.md#outcome) | 457 (v1 core), 603 (v1 core), 1339, 1497, 1605, 1621, 1690 *(v1)*; 895, 1028, 1220, 1540, 1705 and DL tail *(Wave G)* | Persisted kept property hierarchies and direct individual types (`1380`) and frame justification links (`1381`) have landed in `E9` Part 1. Complete SNOMED CT off-writer hold-time measurements (`1497`), binding selectors (`1339`), quiet Intel default confirmations (`1605`, `1621`, `1690`) and the external bridge/justifications (`457`). Tableau counting search (`895`), global proof (`1220`), wine ablations (`1705`), rooted scheduling (`1540`) and ORE tuning remain in Wave G. |
| [C30](specs/C30-resource-catalog/SPEC.md#outcome) | 1472 *(v1 Intel check)*; 458 tail, 526, 1471 *(Wave G)* | Verified credentialed ingestion, resumable downloads (`1390`), persistent manifests (`1391`, Reader 14), search/OLS4 licence gates (`1470`) and vocabulary lock-bump proposals have landed in `E5`. Graph Store licence check Intel latency confirmation (`1472`) remains open; automatic remote mirroring, X18 composition, offline backup licence gates (`1471`) and Croissant export (`526`) follow in Wave G. |
| [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | 459 (v1 `F1`/`F5`), 1376, 1456 *(v1)*; 1163, 1377, 1457, 1730 *(Wave G)* | Lint checks (`1138`), general merge requests (`1139`), preview verdicts (`1375`), managed runs-graph registration (`1378`) and configurable bounds (`1455`) have landed in `E6`. CLI/MCP/binding/UI gate controls (`1376`, `1456`) remain in `F1`/`F5`; gated replays (`1377`), graph-restricted MCP merges (`1457`), assertion-aware checks (`1163`) and conservativity (`1730`) follow in Wave G. |
| [F25](specs/F25-git-sync-and-remotes/SPEC.md#outcome) | 1601–1604 *(v1)*; 460 *(Wave G)* | Close streaming imports, per-dataset roots, webhook rate limits and clone/restore tracking branches (`F3`). Two-way server remotes (`460`) follow replication in Wave G. |
| [U12](specs/U12-ontology-workbench/SPEC.md#outcome) | 457 (v1 core), 610, 611, 638, 639, 657–660, 662, 706, 707, 736 *(Intel check)*, 741, 751, 765, 1045, 1631, 1762 *(v1)*; 628, 640, 641, 769–772, 782, 783, 806–808, 821, 1630, 1655–1659 *(Wave G)* | Classifier-backed property and individual frames (`1380`), justification links (`1381`), Individuals paging (`749`), narrower head fallbacks (`1297`) and cold OWL mapping optimizations with a 1M-class cache (`736` implementation; release-build Intel confirmation open) have landed in `E9` Part 1. Persisted/unified entity search, large thesaurus paging, cross-dataset labels, edit-mode forms, co-editing query-pool admission and the read-only schema diagram complete in `F4`. Separate discussions, bulk edits, concept tagging, store-wide co-editing and multi-vocabulary per-branch governance follow in Wave G. |
| [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | 234, 236, 238, 239, 404, 450 *(v1)*; 43, 230, 233, 237 *(Wave G)* | Close Phase 1 materialized mapping task, CSVW, function, blank-node, JSON-number and Python cancellation gaps (`F1`, `F2`). Phase 2 virtual graphs (`43`), PostgreSQL/DuckDB connectors (`230`), cloud Parquet (`237`) and the Mappings UI (`233`) follow in Wave G. |
| [G01](specs/G01-geosparql/SPEC.md#outcome) | — | Server CLI `--geo-grids DIR` (`24`) has landed in Wave E. Intentional default divergences remain explicit, since a Jena-compatible geometry mode is not adopted. |
| [P01](specs/P01-python-bindings.md#outcome) | 40, 58 (v1 core) *(v1)*; 32, 33, 445 *(Wave G)* | Complete PyPI publication on Linux/macOS/Windows x64/arm64, Python async admin coverage and footprint targets (`E1`, `F7`). Reusable plans (`32`), per-call overhead (`33`, `445`), PyPy and free-threaded wheels follow in Wave G. |
| [P03](specs/P03-query-extensions.md#outcome) | 25 (v1 core), 1212 *(v1)*; 1182, 1199 *(Wave G)* | Complete Rust panic-payload containment (`1212`) and dynamic registered dispatch (`25` core in `F1`, `F2`). Foreign callback batching, extra aggregate arities, native Java dispatch and batch-order contracts (`1182`, `1199`) follow in Wave G. |
| [P04](specs/P04-jvm-bindings/SPEC.md#outcome) | 25 (v1 core), 58 (v1 core), 76, 946 *(v1)*; 32, 33, 405 *(Wave G)* | Complete Maven Central publication, Jena integration harness and sorted batch probe (`F1`, `F2`, `F7`). Reusable plans (`32`), per-call overhead (`33`), musl JVM natives and shared test hooks (`405`) follow in Wave G. |
| [P05](specs/P05-node-bindings.md#outcome) | 58 (v1 core), 329, 946 *(v1)*; 32, 33, 44, 405 *(Wave G)* | Complete npm publication (`F7`), sorted batch probes and borrowed-term controls (`F1`). Reusable plans (`32`), per-call overhead (`33`), WebAssembly (`44`) and shared test hooks (`405`) follow in Wave G. |
| [X05](specs/X05-streaming-query-execution.md#outcome) | 7, 84, 1144, 1197 *(v1)*; 1080, 1106, 1165 *(Wave G)* | Settle non-star n-ary planning (`84`), spooled merge writer charging (`1144`), 12-thread Intel cursor checks (`7`) and EXISTS key-set warm-up (`1197`) in `D10`. Rare-branch EXISTS and cursor EXPLAIN counters follow in Wave G. |
| [X06](specs/X06-benchmark-coverage.md#outcome) | 1 (v1 core), 8, 91, 293 (v1 core), 1754 (>5% regressions) *(v1)*; 290, 291, 292, 299, 575–577, 1082, 1083 *(Wave G)* | Qualify the 6 core benchmark cells and recover >5% algorithmic regressions in `D10`/`E1`. Deferred cells, external comparators and pre-merge sub-5% checks follow in Wave G. |
| [X07](specs/X07-cold-sparse-reads.md#outcome) | 7 *(v1)*; 513, 516, 572–574, 1273, 1274 *(Wave G)* | Keep `7`'s 12-thread Intel confirmation in `D10`. Idle-start, dense-export and lookahead follow-ups (`513`, `516`, `572`–`574`, `1273`, `1274`) stay in Wave G. |
| [X08](specs/X08-disk-spill-and-server-memory.md#outcome) | 1, 7, 40, 88 *(v1)*; 496, 497, 510, 511 *(Wave G)* | Complete 12-thread Intel checks (`7`), RSS/allocator footprint (`40`, `88`) and core scale runs (`1`) across `D10` and `E1`. Spilled-join order restoration (`496`), value-ordered DISTINCT (`497`), alternative-path streaming (`510`) and alternative-closure edge-relation checks (`511`) follow in Wave G. |
| [X09](specs/X09-group-commit-by-default.md#outcome) | 170, 448, 1490 | Settle the reader tail of the parallel checkpoint and the small indexed group-commit checks (`E1`), and confirm serial WAL latency (`1490`, implemented in `E11`) on a quiet Intel host before switching the default writer to Format 6. |
| [X11](specs/X11-index-compression-and-predicate-patterns.md#outcome) | 160, 241, 949 *(Wave G)* | Keep FSST opt-in and defer FSST and front-coding lookup tuning (`160`, `241`, `949`) to Wave G. |
| [X12](specs/X12-release-engineering.md#outcome) | 58 (v1 core), 59, 60 (v1 core) | Lock v1 HTTP/CLI/library compatibility checks (`F6`) and publish packages and server images (`F7`) verified against the enforced glibc floor and static musl checks. Extended deprecation signals and metrics/MCP compatibility harnesses follow in Wave G. |
| [X19](specs/X19-charged-buffers/SPEC.md#outcome) | 1144, 1185, 1187, 1192 *(v1)*; 1237 *(Wave G)* | Move the spooled merge writer onto `create_charged` and tighten `cursor_alloc_audit.rs` (`1144`, `1192`), and complete X19 criterion 4 instruction counts and Intel timing for moved grouping, sort/filter and cursor operators (`1185`, `1187`, `1192`) in `D10`. Streamed DISTINCT small costs (`1237`) follow in Wave G. |
| [U02](specs/U02-shape-driven-forms/SPEC.md#outcome) | 612, 614 *(v1)*; 613, 615 *(Wave G)* | Deliver node-level `sh:or`/`sh:xone` sub-forms and blank-named graph contexts with source admission (`F5`). Editable complex paths (`613`) and remaining target producers (`615`) follow in Wave G. |
| [U04](specs/U04-live-query-profiling.md#outcome) | 27 *(v1 core + Wave G tail)* | Deliver the running-query registry and cancel-by-ID in server and UI (`F5`). Live operator progress, hotspots and verified C18 rewrites follow in Wave G. |
| [U06](specs/U06-large-graph-rendering.md#outcome) | 29 *(Wave G)* | Cached server layouts, binary transfer and GPU frame-rate tests follow in Wave G. |
| [U07](specs/U07-data-quality-and-schema-diagram.md#outcome) | 121, 457 (read-only schema diagram) *(v1)*; 31, 120 *(Wave G)* | Deliver conclusive fix previews (`F5`) and the read-only schema diagram (`F4`). Per-commit quality history (`31`) and record-backed overlays (`120`) follow in Wave G. |
| [U08](specs/U08-visual-query-builder.md#outcome) | 101 *(Wave G)* | Phase 3 `UNION`, `GRAPH`, inline `VALUES`, `MINUS` and `FILTER NOT EXISTS` editing follows in Wave G. |
| [U11](specs/U11-linked-views.md#outcome) | 140 *(v1 core)*; 141, 142 *(Wave G)* | Deliver Explore map/facets branch selection and month-bucketed date facets (`F5`). Leiden coloring, mobile facet tab, GPU frame tests (`141`) and persisted/filtered projections (`142`) follow in Wave G. |

### Scope decisions for partially complete capabilities

These decisions fix what completes the adopted v1 capabilities and boundary areas in the [capability matrix](CAPABILITIES.md#capability-status).

* Formatting, linting and command-line tools are complete. Item 55 is a Wave G follow-up outside that capability.
* Paths and graph algorithms complete for v1 with item 8 (`F2`, `F1`). OpenCypher procedures belong to item 20 under additional query languages, and the C23 writer belongs to item 36 under batched updates and triggers. Weighted-betweenness extensions (79, 80) and confirmed micro-cost checks (276) stay in Wave G.
* Server and Fuseki integration completes for v1 with items 76 and 51 (`F2`), together with SERVICE and stored-query controls in 1125, 1340–1342, 1349 and 1355. GraphQL Phase 2 (37) and ARQ extras (69) stay in Wave G.
* GeoSPARQL completes for v1 with item 24 (`E2`). A Jena-compatible geometry mode is not adopted, and exact arithmetic on curves, GML solids, 3D constructions and splitting lines at crossings are not part of the capability.
* Hybrid ranking completes for v1 with authorized reciprocal rank fusion over full-text and vector ranks under Wave E search qualification (`E2`: items 34, 35, 50, 75, 82, 1030 and 1031). Deeper search extensions (464), typeahead, spatial matches, graph paths and learned rankers stay in Wave G.
* Incremental views (`17`) reach Core complete for v1 via asynchronous table, branch and inferred views with provenance, containment and WebSocket/MCP/bindings/UI support (`D7`, `E7`, `F1`, `F5`). Asynchronous graph views (`420`), synchronous commit-time views (`421`, `422`) and compiled C12b protections (`428`) stay in Wave G.
* OWL 2 classification (`603`) remains honestly Partial with bounded DL and strict refusal for v1 after completing ontology scale and SNOMED CT hold-time measurements (`539`, `1497`) and quiet Intel default confirmations (`1605`, `1621`, `1690`), alongside the external DL bridge in 457. Full DL tableau search (`895`) and global proof completion (`1220`) stay in Wave G.
* Maintained analyses (`340`) cover Phase 1 and the core Phase 2 C26 publication and invalidation path (`KIND_ANALYSIS`, item `899`); remaining Phase 2 C27 timers (`341`) and CLI/UI/MCP workflows (`901`) complete in v1, while Phase 3 incremental analysis maintenance over item 17, configurable auto-refresh debounce/backoff/quotas and redacted orphaned-UUID listing stay in Wave G under `340`.
* SHACL 1.2 and ShEx 2.2 compatibility boundaries (`RESTRICTS` and `EXACTLY` in ShEx 2.2; reifier constraints, `sh:uniqueValuesFor`, `sh:subsetOf`, `sh:someValue`, `sh:rootClass`, `sh:singleLine`, custom functions and node expressions in SHACL 1.2) remain explicitly deferred under Wave G (item 465) until the W3C drafts stabilize or an adopted workload requires them.

### Shared acceptance and ownership

The numbered items below preserve item-level requirements. Use these shared checklists
when related work would otherwise repeat a comparison or implementation.

| Contract | Owners and separate checks |
|---|---|
| Parent indexes | Items 17, 453, 455, 456, 457, 458, 459, 460 and 603 index their numbered phases and gates. Schedule and count each deliverable under its owning item and wave. |
| Horn timing | Item 1621 (`E9`) owns the realness and Horn subsumer Intel confirmation cells. Item 1028 (Wave G) owns unchanged-input and layout cells. Use matched release builds on one quiet Intel host. |
| EL layout and cost | Item 1028 (Wave G) tracks `ore_ont_13482` four-thread drift and one-thread `.text.sparkles_sat` layout cost, the wider EL cohort and Horn-era equal-conclusion costs as separately attributed cells on matched `MBX_LEARNED_INCREMENTAL=false` builds. Compare results within each matched host and build configuration. |
| Default-route safety | Item 1605 (`E9`) owns the counting-default Intel checklist, with distinct few-thread, several-thread, data-attempt and small-cost cells. Item 1690 (`E9`) owns rooted-default qualification for EL and failed DL setup. |
| Rooted regression cases | Wave G items 1540, 1410 and 1715 retain the `shoi-022`/`part022 p01` rooted scheduling gate, root-unit fixtures and universal-probe fixtures respectively. |
| Incremental classification | Wave G items 953, 954, 955, 1010, 1365 and 1596 share matched kept-versus-fresh taxonomy, coverage, peak and retained memory and first-edit evidence. |
| Cold ontology preparation | Item 539 (`D8`) owns admission, cancellation and cold-read acceptance. Items 736, 1297 and 749 (`E9`) own whole-ontology mapping, fast-head fallbacks and Individuals scans respectively. |
| Merge review | Item 1139 (`E6`) owns general proposed merges and item 459 retains non-semantic usage checks. Wave G items 1730 and 1655–1659 own semantic conservativity and governed-vocabulary extensions. |
| Locality and mapping | Wave G items 1731 and 1733 own locality extraction and semantic SSSOM certification. MIREOT and import refresh stay separate from locality. |
| Derivation and witnesses | Items 18 (`D11`), 429 (`E7`), 558 (`D11`) and 836 (`D6`) share rule names, input identity and coverage tests for v1 alongside the delivered Ask `reviewedOnly` and `inferences = "supported"` protections; item 18 covers the remaining C25 evidence read-contract `reviewedOnly` integration. Wave G items 556, 557 and 1732 own stored derivation persistence, absence-atom negation witnesses and offline certification. |
| Views and live queries | The delivered server-wide live-query cap applies to 423's transport (`E7`). Item 221 (`E7`) supplies the inferred input to 429's provenance (`E7`). Exercise each check independently. |
| Release and backup | Items 58 and 59 (`F7`) own package and server artifacts verified against the enforced `manylinux_2_28` glibc floor and static musl symbol checks. Item 1336 (`D4`) owns CLI/HTTP operator commands for shadowed Object Lock recovery, item 1755 (`D4`) owns the F11 §6.4 / A11 10.5M-quad FastCDC default and reserved repository-zstd measurement gate, and Wave G item 65 owns later encryption and key workflows. |

## Tier 1: now

These items supply evidence, durable execution, time profiles and recovery.
The [delivery checks](#delivery-checks) determine which parts come first.
Item 340 waits for the C25 records and C26 publication contract it uses. Ask completion
continues within its caller-visible evidence and measured-latency scope.

| # | Item | Spec | Size | Value |
|---|---|---|---|---|
| 785 | **Notification schema bounds and the last two events.** The OpenAPI schemas of the `notifications` kind leave out the bounds on tags, recipients and channels that the server checks, and the `repeatEvery` pattern refuses some durations the server takes while it allows `0s`, which the server refuses. Add the bounds the schema can express, align the pattern with the server's duration parser, and extend the schema parity test to the server's validation and its boundary cases. Two events also remain. A dataset event, `repository.refresh.failed`, is raised when the background repository refresh fails a number of consecutive times that the dataset's settings choose, and repeats at most every `repeatEvery` until a refresh succeeds. `backup.overdue` counts missed scheduled instants from the time a policy was enabled when it has no success yet, so a new policy whose runs never start raises it. Both rules go into C21 §3.1 first. | [C21](specs/C21-outbound-notifications.md#outcome) | S–M | Low |
| 409 | **Controlled preparation cost follow-ups.** Covered disclosure rows now join by snapshot ID under the preparation budget, and legacy masks meter their delta writes. Confirm on a quiet Intel host that legacy mask preparation is no slower and measure the guarded per-row disclosure cost. | [C29](specs/C29-bounded-view-preparation/SPEC.md#outcome) | S | Medium |
| 900 | **Batch publication kind for jobs.** A registered kind whose publication verifies a pinned C23 iterator identity, a fenced batch position and the prior checkpoint, so a batched update runs as a sequence of idempotent publications over the delivered C26 durable-jobs substrate. | [C26](specs/C26-durable-jobs-and-delivery.md#batch-publication-acceptance) | M | Medium |
| 901 | **Job and analysis handles in the CLI, bindings, MCP and the UI.** Python, Node and JVM handles mirror `Dataset::jobs()`, the CLI adds `sparkles analysis` subcommands (`define`, `run`, `status`, `results`, `reconcile`) per F22 §8, MCP exposes redacted inspection, and the UI gains job and delivery pages. Existing task routes link to a durable job where one exists. | [C26](specs/C26-durable-jobs-and-delivery.md#9-delivery-phases), [F22](specs/F22-analysis-lifecycle.md#8-routes-and-surfaces) | M | Medium |
| 935 | **Overhead of the control log and its checkpoints (v1 core in `D2`, tail in Wave G).** Run one quiet Intel sanity check in `D2` confirming writer tail latency under mixed reads and writes on a store without jobs matches the build before the control keyspace. Submission, renewal and publication latency sweeps, the cost of synchronizing a control-only frame, recovery time at open, resident memory of the control state per run and `control.bin` 64 MiB checkpoint threshold tuning follow in Wave G. | [C26](specs/C26-durable-jobs-and-delivery.md#8-acceptance-and-verification) | S | Medium |
| 936 | **Clones that keep job records.** A clone starts with an empty ledger and the source's settings. Copy the source's records into the clone under new run, attempt and lease identities, paused as restored work is, so a clone used for testing or a fork can resume the source's queue on purpose. | [C26](specs/C26-durable-jobs-and-delivery.md#73-backup-restore-and-clone) | S–M | Low |
| 341 | **Valid time event-time UI, expiry integration and binding parity.** Version 1 RDF resources, authenticated availability and validity records, `temporal` settings and the `POST /{ds}/temporal/select` NDJSON projection helper are available. Add the event-time UI controls (**Recorded state** and **Valid time**, A11), C26 expiry job fencing with F22 invalidation integration (Phase 3, A12–A14) and `evidence.project_validity` binding parity across Python, JVM and Node.js. | [C27](specs/C27-valid-time-profiles.md) | M | High |
| 340 | **Maintained analyses Phase 3 and auto-refresh follow-ups (Wave G).** Phase 1 and the core Phase 2 C26 publication and invalidation path (`KIND_ANALYSIS`) are complete under item 899, while remaining Phase 2 C27 timers and CLI/UI/MCP workflows are tracked under items 341 and 901. Deliver Phase 3 incremental analysis maintenance over item 17, configurable auto-refresh debounce, backoff and quota controls, and redacted list entries for orphaned private analysis UUIDs in Wave G. | [F22](specs/F22-analysis-lifecycle.md) | L | High |
| 58 | **Packages and async coverage (v1 core in `F7`, tail in Wave G).** Python async queries, bounded cursors and transactions are available. For v1 (`F7`), publish PyPI, Maven Central and npm packages for Linux, macOS and Windows x64/arm64 and finish Python async admin and bulk coverage against the X16 Phase 1 compatibility boundary. PyPy wheels, free-threaded Python wheels and musl JVM native builds follow in Wave G. | [X12](specs/X12-release-engineering.md), [P01](specs/P01-python-bindings.md#async-datasets-and-cursors), [P04](specs/P04-jvm-bindings/OUTCOME.md#roadmap-follow-ups-2026-10-12), [P05](specs/P05-node-bindings.md#roadmap-follow-ups-2026-10-12) | M–L | High |
| 59 | **Server binaries and published container images.** Linux glibc (`manylinux_2_28`) and static musl candidate pipelines pass packaging, symbol-version and installed persistence checks. Other platforms, provenance, releases and container publication remain. The HTTP client should start without a system CA store, and the candidate workflow should run on demand, on a schedule and for packaging changes, with tests that import its preflight script. The delivered X16 Phase 1 format cutoff established the release compatibility boundary ahead of publication. | [X12](specs/X12-release-engineering.md) | M | High |
| 60 | **API stability policy (v1 core in `F6`, tail in Wave G).** Lock v1 HTTP, CLI and core library/binding compatibility checks and verbose version reporting in `F6`. Extended deprecation signaling and metrics/MCP compatibility harnesses follow in Wave G. | [X12](specs/X12-release-engineering.md) | S–M | High |
| 1755 | **Backup chunking and codec measurement gate.** Opt-in FastCDC vocabulary chunking, raw/LZ4 repository storage and the `compaction_upload_gate` and `repository_codec_probe` harnesses are available, and the reserved zstd tag refuses cleanly. Run the F11 §6.4 / A11 10.5M-quad (1% and 10% new terms across compactions) upload-byte measurement to decide whether FastCDC meets the 30% upload-reduction gate for default enablement, and record comparative evidence for the reserved repository zstd codec. | [F05](specs/F05-snapshot-repositories/OUTCOME.md#roadmap-follow-ups-2026-10-12), [F11](specs/F11-encryption-at-rest.md#64-the-gate), [X01](specs/X01-compression-codecs.md#remaining-codec-decisions) | S | Low |
| 1336 | **Object Lock version visibility CLI and external inventory.** Core `sparkles-backup` library recovery (`ProtectedVersions`, `protected_versions`, `shadowed_objects`, `restore_protected`) is available. Expose CLI and HTTP operator commands to export, verify and restore an external protected-version inventory when an unconditional write shadows protected S3 versions. | [F05](specs/F05-snapshot-repositories/OUTCOME.md#object-lock-version-visibility) | S | Medium |

## Tier 2: high-impact features and the scale foundation

| # | Item | Spec | Size | Value |
|---|---|---|---|---|
| 17 | **Incremental computation core (v1 core in `D7`/`F1`/`F5`, tail in Wave G).** This parent indexes [open F13 phases](#parts-of-item-17). Asynchronous table, branch and inferred views, `view.json` format 3 (branch selection, `keepCommits` and provenance), WebSocket live queries, parallel passes and `view:witness`/`view:why` provenance (`423`, `223`, `427`, `221`, `429`) have landed in `E7`. For v1, close write-screen verification (`226`) and MCP/Node/JVM/UI surfaces (`424`–`426`). Asynchronous graph views (`420`), synchronous commit-time views (`421`, `422`), compiled C12b protections (`428`) and circuit micro-optimizations follow in Wave G. | [F13](specs/F13-incremental-views-and-provenance.md#outcome) | XL | Very high |
| 18 | **Explanations: C25 evidence read-contract `reviewedOnly` over derived facts.** Demand derivation trees, bounded why-not searches, entailment diffs, minimal justifications, `inferences = "supported"` triple protections and Ask `reviewedOnly` over derived facts are available. Replace the conservative `LegacyReviewedOnlyHideInferred` fallback in `crates/sparkles/src/evidence/contract.rs` so the C25 evidence read contract enforces provenance-aware `reviewedOnly` visibility over materialized inferences instead of hiding all inferred facts. | [F18](specs/F18-explanations-and-entailment-diffs.md) | S | High |
| 100 | **Reports for distinct audiences.** Planned named GraphRAG configurations have separate principals, projections, guarded reports and review histories, with an explicit default and shared dataset spending limits. | [C22b](specs/C22b-report-configurations.md) | M | High |
| 65 | **Encryption.** Finish key workflows, Vault/cloud KMS and recovery export, then Phase 2 write-only age-recipient repositories and age identities. Phase 3 live-dataset and Phase 4 derived-index encryption follow; item 1755 owns the shared chunking gate. A delayed initializer with the wrong key should remove its own leftover intent, and the marker-attachment branches should share one helper. | [F11](specs/F11-encryption-at-rest.md#roadmap-follow-ups-2026-10-12) | L–XL | High |
| 7 | **Batch-oriented execution and disk spill (v1 core in `D10`, tail in Wave G).** Spill is on by default and the full-scale spill matrix passes. Close the 12-thread quiet Intel confirmation in `D10`. Concurrent decode-ahead measurements follow in Wave G. | [X08](specs/X08-disk-spill-and-server-memory.md) Phase 2, [X05](specs/X05-streaming-query-execution.md#roadmap-follow-ups-2026-10-12) | L | Very high |
| 453 | **Unified executor (v1 merge in `D10`, tail in Wave G).** This parent indexes the [numbered phases](#numbered-phases-of-items-453-455-and-456) and the [X14 plan](specs/X14-unified-executor/PLAN.md). Shared whole-input physical kernels, single-batch cursor credit and MCP/binding query credit are available. For v1, close remaining X19 charged-buffer gates (`1144`, `1185`, `1187`, `1192`), eager arithmetic `FILTER` heap parity (`crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs`, `eager_order_and_filter_fit_their_decoded_keys`), quiet Intel confirmation of regression recovery (`293`, `534`, `1754`), conditional merge and EXISTS key-set warm-up (`854`, `1197`) and full mode removal (`D10`). Bounded exchange (`857`), ripple joins (`947`, `952`) and parallel grouping tuning (`1066`) follow in Wave G. | [X14](specs/X14-unified-executor/README.md) | XL | Very high |
| 454 | **Join algorithms and estimation (`E12` quiet Intel query screens).** Characteristic pairs (`697`), bounded key-probing and sampled large-input/subplan estimates (`698`, with a deterministic 8 single-column interior-read limit per group), single-pattern degree caps (`699`), constant-restriction domain identity (`875`), per-split DP planning cost (`876`), constant-subject star estimates (`877`), short-query parallel split thresholds (`878`) and factorized join costing have landed. Run the quiet Intel X15 query screens (including large predicates over 8 blocks and short WatDiv `F`/`C` queries, exercising item `698`'s 8 single-column interior-read limit and first-versus-repeated pair queries); adaptive re-optimization, general factorized results and reachability indexing remain in Wave G. | [X15](specs/X15-join-algorithms-and-estimation/README.md) | S | High |
| 700 | **Versioned binary, lazy-loaded and memory-mapped planner statistics (Intel confirmation).** Version 1 memory-mapped `stats.bin` (Reader 17) with lazy validation and in-place planner reads has landed in `E1` Part 1. Confirm cold-open time, retained heap and first-query latency on DBpedia and WatDiv 100 on a quiet Intel host. | [X15](specs/X15-join-algorithms-and-estimation/README.md) | S | Low–medium |
| 455 | **Storage consolidation and tiered segments (`E11` quiet Intel timing gates and server tier wiring).** X16 Format 6 (Reader 15) with partitioned vocabularies and partial compaction, library-level X17 tiered hot/cold segments (Reader 16) with verified cache, and `--lazy-open`/`--idle-unload` have landed with Format 5 kept as the default writer. Confirm Format 6 quiet Intel timing gates alongside `1490`, `847` and `1097` before switching the default writer; server backend configuration, transfer scheduling and a production S3 adapter remain open under `1764`, and X18 fragment composition remains in Wave G. | [X16](specs/X16-storage-consolidation/README.md), [X17](specs/X17-tiered-segments/README.md) | S | High |
| 8 | **Graph-algorithm library.** Algorithms and graph lenses are available. The full Graphalytics harness, algorithm-name completion, richer background progress and the remaining binding and JVM surfaces for the existing algorithms remain. New algorithms belong to item 463. The C23 writer is item 36 and openCypher procedures are item 20. JVM statistics inside a transaction use a binding copy of the library's statistics code, while Node.js and Python statistics read only the head, so a library method that takes the snapshot should give the bindings one implementation. | [F14](specs/F14-graph-algorithms.md#outcome) | S–M | High |
| 9 | **Materialization at scale (remaining durable derived storage).** F16 Phases 2–4 bounded implementation has landed in `E10`: opt-in `storage=layer` (`derived-<seq>.bin` v1 disposable cache), canonical `owl:sameAs` representatives across materialization and demand, incremental equality maintenance and immediate propagation for positive single-atom relabeling rules. Durable block-file derived storage, generation remapping, optional retained histories, query presentation modes and general concurrent scheduling remain open. | [F16](specs/F16-materialization-at-scale.md), [C08](specs/C08-inference-freshness.md#roadmap-follow-ups-2026-10-12) | L | High |
| 456 | **Reasoning engine.** The [F23 plan](specs/F23-reasoner-core/PLAN.md) sets the order and acceptance for derivation records in 836, stratified maintenance in 837, relation planning and aggregates in 839, and maintained SHACL rules in 958. | [F23](specs/F23-reasoner-core/README.md) | XL | High |
| 14 | **Adaptive compaction thresholds and embedded auto-compaction.** Per-block delta planning by rank, ordered IRI tail vocabulary extension and Node.js publication progress callbacks are available. Add adaptive compaction thresholds, automatic compaction in embedded use and quiet-host threshold measurements. | [C13](specs/C13-automatic-compaction.md#roadmap-follow-ups-2026-10-12), [P05](specs/P05-node-bindings.md#operation-progress) | S–M | Medium–high |
| 15 | **Ingestion of images and audio.** Qualify PNG and WAV first, with cited image descriptions or OCR regions and timestamped transcripts. Test unsupported inputs, bounded extraction failure and image-provider restrictions before extending coverage to the remaining C18 formats. | [C18](specs/C18-natural-language-questions-and-ingest/OUTCOME.md#roadmap-follow-ups-2026-10-12) | M | Medium–high |

### Parts of item 17

Item 17 owns the remaining witness integration over the delivered F13 reasoner
witnesses. Compare retained proofs after insertion and deletion with a fresh
derivation. Keep only genuine supports, mark missing evidence as truncated and
restore exactness when the unknown derivations disappear. Follow the
[provenance rules](specs/F13-incremental-views-and-provenance.md#provenance-annotations).
Item 836 (`D6`) delivers inline columnar derivation records, item 558 (`D11`)
covers allocator-exact witness accounting, F18 Phase 3's delivered Ask `reviewedOnly`
and `inferences = "supported"` protections consume the proofs while item 18 (`D11`)
completes C25 evidence read-contract `reviewedOnly` support, and Wave G items 556
and 557 retain stored-closure persistence and absence-atom negation witnesses.

Stage A makes the incremental core safe and supplies what item 19 needs.
Neither item 18's remaining C25 evidence read-contract `reviewedOnly` integration
nor item 19 Phase 3 waits on all of F13 Phase 2 and Phase 3: F18 Phase 3 already
reads the delivered reasoner witnesses, and item 19 Phase 3 builds on the delivered
fixed-point operator. Stage B delivers the rest of Phase 2. Stage
C delivers view provenance. The F13 spec records the design decisions that the
parts follow. Items that affect the write path measure with the
`--views none|async:N|commit:Q|graph:N` option of the write screen, which item
1134 qualifies on Boat or a local host.

| # | Item | Spec | Size | Depends on |
|---|---|---|---|---|
| 420 | **Asynchronous graph views (Wave G).** Add `graph` views with the `View` commit kind, reserved graphs and skolem IRIs over distinct solutions (building on `view.json` format 3 from `E7`). On a dataset that restricts reads, a graph view always needs `declassify: true` with an audit record naming the view, its query, the output graph and the declassifying principal. A view without it marks its output graph when it first writes it. The mark stays with the graph and its history after the view is deleted, with or without `dropGraph`, and under a read-restricting policy only administrators read a marked graph until one declassifies the graph with an audit record. Installing such a policy first suspends every undeclassified graph view, including one that has not written its graph, and applies the restriction before the policy is visible. The mark lives in a versioned dataset file that older releases refuse, and this item defines the format. Tests read a populated output graph across the policy transition, cover a C12b protection that hides an input triple, cover a view with no output yet, and delete the view with and without `dropGraph` before checking that current and historical reads are refused to non-administrators. This is the graph-view counterpart of the `view:{name}` grant of item 222. | [F13](specs/F13-incremental-views-and-provenance.md#22-reading-a-view) | M | None |
| 421 | **Commit-time table views.** Maintain table views inside the commit with a defined position relative to the WAL, a fall back from group commit, and suspension on failure by default. Write-path competitive work goes first. | [F13](specs/F13-incremental-views-and-provenance.md#33-maintenance-passes) | L | None |
| 422 | **Commit-time graph views.** Write a graph view's triples in the commit that caused them. | [F13](specs/F13-incremental-views-and-provenance.md#33-maintenance-passes) | M | 420, 421 |
| 424 | **MCP views.** Add `watch_query`, `list_views` and `read_view` to the MCP server. | [F13](specs/F13-incremental-views-and-provenance.md#24-cli-library-bindings-and-mcp) | S–M | None |
| 425 | **Node and JVM view APIs.** Expose views and live queries in the Node and JVM bindings. | [F13](specs/F13-incremental-views-and-provenance.md#24-cli-library-bindings-and-mcp) | M | None |
| 426 | **Views in the UI.** Add view management and live results to the web UI. | [F13](specs/F13-incremental-views-and-provenance.md#24-cli-library-bindings-and-mcp) | M | None |
| 428 | **Data-dependent protections as views.** Compile protections that depend on data into views, so a live reader no longer recomputes its whole query. | [F13](specs/F13-incremental-views-and-provenance.md#62-live-queries) | L | None |
| 1294 | **Cheaper ordered windows.** An ordered window keeps a sorted vector, so a change that enters it shifts the rows after it, which costs about `k + m` for `LIMIT k OFFSET m`. Keep the rows in blocks with counts, or in a counted tree, so that an offset of 100,000 costs a pass about what a `LIMIT 10` window does. A refill evaluates the window's input with its own operators, about 55 ms for 200,000 ages where the engine's bounded top-k takes about 2 ms. Read the engine's answer when the input's evaluation gives the circuit's ids, which excludes `SAMPLE`, `GROUP_CONCAT` and floating-point sums. Measure both with `window_against_recompute`. | [F13](specs/F13-incremental-views-and-provenance.md#ordered-windows) | S | None |
| 1295 | **The remaining ordered queries in views.** Maintain `LIMIT` without `ORDER BY`, `ORDER BY` without `LIMIT` and a `DISTINCT` ordered by a variable it does not project as windows, give a window's rows the witnesses of their input rows, and keep the order for a view's reads at past commits. `LIMIT` without `ORDER BY` needs a decision on which rows a view reports, since the engine's choice depends on its plan. | [F13](specs/F13-incremental-views-and-provenance.md#ordered-windows) | M | None |
| 1296 | **Positions everywhere a live query streams a window.** Give positions to a window that a whole-query re-evaluation maintains, under inference or protections that depend on the data, merge positioned diffs under `coalesceMs` by position arithmetic tested against a client that applies the events in turn, and send the positioned diff of a resume or a re-evaluation instead of a `reset`. | [F13](specs/F13-incremental-views-and-provenance.md#ordered-windows) | S–M | None |

### Numbered phases of items 453, 455 and 456

Each row names its workstream and design gates. Wave D owns the baseline and
shared contracts. Dependent implementation and scale work follow the named owners.

| # | Item | Spec | Size | Workstream |
|---|---|---|---|---|
| 513 | **I/O hint switch made test-only.** Make `SPARKLES_IO_HINTS` test-only or remove it after item 573 measures dense export reads. | [X14](specs/X14-unified-executor/SPEC.md#test-only-implementation-switches) | S | 453, 573 |
| 1066 | **Parallel grouping over partitions.** Eligible eager groupings with at least `PAR_GROUP_THRESHOLD` and at most `u32::MAX` rows now dispatch to `par::whole_parallel`, which combines contiguous range-split folding with exact `Accumulator::merge` verification for ungrouped and low-cardinality mergeable queries and key-hash partitioning for higher-cardinality groupings and grouped non-mergeable running aggregates with more than one sampled distinct key. Ungrouped non-mergeable plans and grouped non-mergeable plans with at most one sampled distinct key bypass hash partitioning and run sequentially, alongside sequential re-fold and memory-pressure fallbacks. Measure the 12-thread cells on `forge` and keep parallel dispatch only where it measures faster than sequential grouping. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#one-grouping-operator) | M | 453 |
| 1195 | **The per-row cost of whole-row output in the engine's encoders.** The explicit row mode keeps whole rows together before committing output to the response, which originally cost TSV 0.22 to 0.41% of the instructions per request on `export-500k` and `optional-chain` on wally (8 to 12 instructions per row, inside the encoder's 7 to 11% gain over the sparesults writers). Quiet `atlas` timing of `fd47b7ae..726563ad` confirmed three small costs that pass the gate: `workload-native-eager-1t` `order-by-full` at 1.0029× (95% CI 1.0008–1.0048, +2.43 ms, 13/16 slower), `literal-tsv-eager-1t` `escape-straddle` at 1.0017× (95% CI 1.0008–1.0031, +3.76 µs, 14/16 slower), and `short-native-streaming-1t` `predicate-counts` at 1.0010× (95% CI 1.0007–1.0050, +2.00 µs, 23/24 slower). Whole-row boundary movement is now encoded in the open output offset (`0bce4bc5d`); check `order-by-full` execution placement and rerun the same quiet `atlas` A/B (`fd47b7ae` against the current tip) until it shows no real cost, before Wave D executor integration (2026-12-31). | [X14 plan](specs/X14-unified-executor/PLAN.md#item-828-one-columnar-writer-per-format-over-batch-sources) | S | 453 |
| 1125 | **SERVICE responses that put their results before their head.** The streamed SERVICE reader parses a SPARQL JSON response as it arrives, so a response whose `results` member comes before its `head` cannot stream. The strict cursor policy refuses such a response with a SERVICE error, and other execution buffers it under a charge. Decode either order as it arrives, for example by holding the rows' raw terms until the head names the variables. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#streamed-service-text-and-history-readers) | S | 453 |
| 1154 | **One pass over a cached SERVICE answer's triple terms.** On a cache miss the streamed SERVICE reader copies each row into the cache entry, and `Tee::push` looks up, weighs, sizes and copies each name's term separately. Fold these into one pass over the row's terms, and measure the change before keeping it. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#streamed-service-text-and-history-readers) | S | 453 |
| 1155 | **A text search whose limit is above `maxHits`.** A constant text search with a limit above the configured `max_hits` still builds a table of up to `max_hits` rows before its first answer, since the cursor fixes its route when it builds the operator and `max_hits` is known only once the index is ready. Route it through the streamed text reader when the resolved index shows that the limit exceeds `max_hits`. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#streamed-service-text-and-history-readers) | S | 453 |
| 1157 | **Exact batch caps near an exhausted budget.** The text reader sizes each batch from the memory the budget has left, and its sizing does not account exactly for the buffer's own overhead, the 192-byte hand-out header or the release of its hit list when the remaining hits are duplicates or skipped. A one-row batch about 200 bytes before the budget runs out can therefore keep the text reader charged where a precise rule would release it, though no answer changes. Size the batches of the text reader and of the other cursor operators from exact amounts, add a fixture whose text index holds physically deleted documents so that the alive filter is tested, and pin in the text heap test that the reader charges before it reserves. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#streamed-service-text-and-history-readers) | S | 453 |
| 1129 | **The streamed count of a join on two variables.** Count matching runs directly in the shared multi-key merge and preserve eager work parity in `count_join_counts_a_streamed_join`. Measure both inputs and pair indices against the streamed peak. Rerun the `foaf:knows` reversal case at 1.81 times eager on one-thread forge (9.58 versus 5.28 ms) and 2.26 times base instructions on stanley. | [Synthetic results](benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) | S | 453 |
| 1235 | **Streamed `q9-star` on main since bccc5f7b.** On forge with 12 threads, main at 5f3f69c2 runs the streamed geo `q9-star` at 1.078 of bccc5f7b, mostly because its servers reach the query's fast mode less often, as the [leaf cursors results](benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) show. Find what sets the fast mode, bisect the merges between the two commits on it and remove the cost within two batches. | [Synthetic results](benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) | S | 453 |
| 1185 | **Grouping charged-buffer Intel timing confirmation (X19 criterion 4).** Grouping and aggregate state in `sparql/group` and `cursor/group.rs` moved onto pre-allocation `Charged` buffers with `cursor_memory_audit.rs` passing `Allowance::EXACT`. Confirm X19 acceptance criterion 4 with unbounded instruction counts and an Intel timing run on moved grouping queries. | [X19](specs/X19-charged-buffers/README.md) | S | 453 |
| 1187 | **Decoded sort and filter key Intel timing confirmation (X19 criterion 4).** Decoded `ORDER BY` and `FILTER` keys in `sparql/exprcache.rs` and `sparql/sortkey.rs` settle to their built sizes with `cursor_memory_audit.rs` passing `Allowance::EXACT`. Confirm X19 acceptance criterion 4 with unbounded instruction counts and an Intel timing run on `ORDER BY` and `FILTER` queries in both eager and cursor modes. | [X19](specs/X19-charged-buffers/README.md) | S | 453 |
| 1192 | **Charged-buffer spooled merge writer and Intel timing confirmation (X19 criterion 4).** Every cursor heap-parity fixture in `crates/sparkles-core/tests/heap_audit/cursor_memory_audit.rs` passes `Allowance::EXACT`. Move the spooled merge writer in `crates/sparkles-core/src/sparql/cursor/merge.rs` from uncharged `create` to `create_charged`, tighten `SPOOLED_ALLOWED` in `crates/sparkles-core/tests/heap_audit/cursor_alloc_audit.rs` alongside item 1144, and confirm X19 acceptance criterion 4 with unbounded instruction counts and an Intel timing run for the moved cursor operators. | [X19](specs/X19-charged-buffers/README.md) | S | 453 |
| 947 | **First-rows inner hash join for small demand.** A LIMIT or ASK over an inner hash join pulls it through the cursor, which builds the hash index of one whole input before its first row. A `LIMIT 1` over the join of two 65,537-row inputs therefore peaks at about 7 MB, where the eager limited join it replaced indexed a prefix of one input. Read both inputs a few rows at a time when the demand is small, as the keyed ripple join does, and measure the memory and time against the whole-input build. | [X14 spec](specs/X14-unified-executor/SPEC.md#outcome) | S | 453 |
| 952 | **Remaining cost of pulled first rows.** Item 827 pulls every ASK and every LIMIT without ORDER BY through cursor operators. On `atlas`, against the build before it, a pulled `LIMIT 1` or `LIMIT 10` over a join of two 3,000-row patterns takes 1.16 to 1.18 times as long and a `LIMIT 500` 1.28 times, a false keyed ASK over two 300-row patterns 1.32 times and over 3,000-row patterns 1.12 to 1.13 times in eager execution, a false ASK over a filtered product of two 300-row patterns 1.19 to 1.37 times, a false ASK over a product with a filtered input 1.09 to 1.16 times, a three-pattern ASK over 3,000 rows 1.06 to 1.07 times and a `LIMIT` over `spk:hasPredicate` 1.05 to 1.07 times. Cut the cursor's setup and per-batch costs, such as building and describing operators and charging small batches, until these come within 5% of the eager path, and rerun the same A/B. | [X14 spec](specs/X14-unified-executor/SPEC.md#outcome) | M | 827, 947 |
| 857 | **Exchange operators across pipelines.** After item 453, compare one bounded exchange with serial and parallel controls on forge at 12 threads. Verify backpressure and cancellation before extending it to partitioned hash builds and cross-pipeline parallel merges. | [X14 plan](specs/X14-unified-executor/PLAN.md#decisions) | L | 453 |
| 852 | **Compact key set for filter-only hash joins.** An eager MINUS, semi join or anti join on one bound key builds the join kernel's flat hash table, whose key slots and grouped rows take about twice the memory of the id set it replaced, about 1.9 MiB against 0.9 MiB for 60,000 build rows, so such a join under a budget spills or fails earlier than before. Give the kernel a key set without grouped rows for the modes that need only membership, in both executors, and measure `minus` and `exists-join`. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#one-join-kernel-library) | S | 453 |
| 854 | **One conditional merge OPTIONAL for both modes.** Both execution modes test the condition over chunks in the shared merge kernel. Recover the two default-route costs from item 570's automatic admission (`forge`, 10.5M quads, 1 thread, `cand-eager-vs-auto` on `92db6953` + `b9e603b6`, listed per query in the [X14 Outcome](specs/X14-unified-executor/SPEC.md#one-join-kernel-library): `knows-exists` `1.0850` / `104.25` to `113.11 ms` / 95% CI `1.0840–1.0870` and `knows-mixed` `1.0668` / `545.16` to `581.56 ms` / 95% CI `1.0627–1.0684`), alongside item 1197's EXISTS key-set warm-up, before the item 453 executor merge lands. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#one-join-kernel-library) | S | 453 |
| 855 | **Id-decided FILTER comparisons skip decoding.** ID-decided `FILTER` expressions now skip distinct decoding passes (`4d5c50d81`). Confirm the improvement on the synthetic `FILTER` queries on a quiet Intel host. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#one-join-kernel-library) | S | 453 |
| 1097 | **Small first POST into an empty dataset (Intel timing confirmation).** First loads into an empty store now take a delta transaction up to `min(bulk_threshold, 8192)` estimated quads (`E11`), with exact delta predicate counts and statistics. Confirm release-build crossover, HTTP POST latency, first-query cost and peak retained delta memory on a quiet Intel host. | [X16](specs/X16-storage-consolidation/SPEC.md#phase-4-one-load-plan-item-831) | S | 455 |
| 836 | **Derivation records and compact provenance (external performance gates).** Compact columnar derivation records (6 bytes per allocated row plus 8 bytes per live binding), intact-proof skip and stale-record repair during deletion, witness seeding and budget-exhaustion retry without records are available in `tier/records.rs`. Run the non-recursive-strata counts experiment (recording the outcome in `PERFORMANCE-EXPERIMENTS.md`) and verify LUBM deletion speedup and full-run parity against Phase 1 on quiet `atlas`. | [F23](specs/F23-reasoner-core/PLAN.md#phase-3-derivation-records-and-compact-provenance-item-836) | S | 456 |
| 837 | **Shared maintenance core (external performance and parity gates).** Exact-mode `TierProgram` over F13 fixed-point, `incr/footprint.rs`, per-list tracking, visit-estimate deletion dispatch and stratified `noValue` maintenance for maintained profiles are available. Confirm small incremental runs and `bench:lubm` incremental parity on quiet `atlas` and verify Nemo closure parity after insertion and deletion on LUBM(1) and OWL2Bench(1). | [F23](specs/F23-reasoner-core/SPEC.md#shared-maintenance-core) | S | 456 |
| 839 | **Native n-ary Datalog core.** Plan joins across named relations and add stratified then monotone aggregates. Verify full-run stratification with negated atoms against item 837's maintenance contract. Canonical null identity remains in item 1005. | [F23](specs/F23-reasoner-core/PLAN.md#phase-6-the-native-n-ary-datalog-core-item-839) | L | 456 |
| 845 | **Reasoner memory parity with Nemo.** Nemo's peak resident set under the `owl-rl` profile at OWL2Bench(1) is about a quarter of Sparkles' on one thread and a sixth at 20 threads, and the [measurements against Nemo](benchmarks/reasoning/RESULTS.md#against-nemo) give the baseline on LUBM and OWL2Bench(5) for both profiles. Measure both engines' resident sets again on one host after item 836 adds the derivation records, and close the gap in the tier's runs and records. It follows items 835 and 836. | [F23](specs/F23-reasoner-core/PLAN.md#decisions) | M | 456 |

### Remaining work for item 7

* The parallel cursor filters and range top-k were measured on 8 vCPUs and still need a
  12-thread measurement on an Intel host. Decoding ahead under many concurrent queries is
  unmeasured.

## Tier 3: big bets

These remaining reasoning, integration and live-profiling phases follow the foundation
and shared capability work above. Each phase keeps its declared prerequisites and acceptance. The ontology and data platform workstreams follow them, rooted in the axiom model of item 71.

| # | Item | Spec | Size | Value |
|---|---|---|---|---|
| 25 | **Query extension completion (v1 core in `F1`/`F2`, tail in Wave G).** Close Rust panic-payload containment (`1212`) and dynamic registered dispatch (`F2`) for v1. Foreign callback batching, extra aggregate arities and native Java dispatch beside ARQ follow in Wave G. | [P03](specs/P03-query-extensions.md#roadmap-follow-ups-2026-10-12) | M | Medium |
| 27 | **Live query profiling and verified rewrites (v1 core in `F5`, tail in Wave G).** The static plan overlay is available. Deliver the running-query registry and cancel-by-ID in the server and UI (`F5`). Streaming per-operator live profiling, hotspots and C18 Phase 6 verified rewrite suggestions follow in Wave G. | [U04](specs/U04-live-query-profiling.md), [C18](specs/C18-natural-language-questions-and-ingest/README.md) Phase 6 | M | Medium |
| 457 | **Ontology workbench (v1 core in `F4`, tail in Wave G).** Persisted classifier-backed frames (`1380`) and frame justification links (`1381`) have landed in `E9` Part 1. Complete Manchester syntax, refactoring, semantic diff, the external DL bridge, arbitrary-axiom justifications and the read-only schema diagram (`F4`). OML textual import (`977`), locality modules (`1731`), semantic SSSOM certification (`1733`) and OWL-to-SHACL closed-world compilation (`1330`) follow in Wave G. | [F21](specs/F21-ontology-api.md#ontology-workbench-workstream), [U12](specs/U12-ontology-workbench/SPEC.md#outcome) | XL | High |
| 539 | **Ontology read scale measurements (F21 A7).** The F21 §4.5 triple-count read budget (`--max-ontology-triples`, `507 ontology-size`) and composed cancellation and deadline polling across retained-state resolution, cache access, cold generation decoding and replay are available. Measure reads, checks and edits on LUBM-1000 and large OBO ontologies against A7 once those corpora are available on a quiet host. | [F21](specs/F21-ontology-api.md#outcome) | S | Medium |
| 1339 | **Kept classification selectors in Python and Node.js.** Give the Python and Node.js `axioms` and `entity` methods the `classification`, `elOnly` and `resultId` selectors that the library, HTTP and the JVM take for kept entity reports and inferred axiom listings, with their tests. Their typed wrappers build fixed arguments, so neither binding can pass the selector. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 1497 | **Off-writer classification publication hold-time measurement.** Durable `classify` publication now prepares the taxonomy encoding and digest against a snapshot off the writer and checks graph freshness under the writer lock. Measure before/after writer hold time on SNOMED CT once the corpus is available. | [F24](specs/F24-owl-classification/SPEC.md#durable-and-automatic-classification) | S | Medium |
| 603 | **Native OWL 2 DL classification at EL speed (v1 core in `D8`/`E9`, tail in Wave G).** Union-universal realization soundness, pre-allocation memory admission and unmapped-triple hygiene are available. For v1, complete ontology scale and SNOMED CT hold-time measurements (`539`, `1497`) and quiet Intel default confirmations (`1605`, `1690`, `1621`), keeping native DL explicitly bounded with strict refusal alongside the external DL bridge. Tableau counting search (`895`), rooted proof (`1220`), wine ablations (`1705`), rooted scheduling (`1540`), root-unit files (`1410`), the EL/Horn layout ledger (`1028`) and ORE outlier tuning follow in Wave G. | [F24](specs/F24-owl-classification/SPEC.md#non-goals) | XL | High |
| 1705 | **Counted equality frontiers in the rooted wine ablations.** Extend checked finite countermodels and unrestricted proofs to recover the exact taxonomies of ablated `ore_ont_13545` and `ore_ont_9890` within 524,288 conclusions while preserving Condition C2 and Horn coverage. | [F24](specs/F24-owl-classification/SPEC.md#item-1705-inert-negative-existentials-and-orders-outside-query-contexts) | M | Medium |
| 1410 | **Root-unit premises on the development files.** Sharing exact root atoms still exhausts 524,288 conclusions on `ore_ont_12698` and `ore_ont_9540`. Recheck marker-repair, universal and Pred work on `ore_ont_12698`, and repeated ground Hyper conclusions and context index memory on `ore_ont_9540`. Verify exact HermiT taxonomies within the fixed bound on one and four eager workers on the diagnostic rooted route, with ordinary Horn coverage preserved. | [F24](specs/F24-owl-classification/SPEC.md#the-shared-root-atom-experiment) | M | High |
| 1220 | **Complete the rooted selection proof.** Construct fragments that allow outside witness facts and respect shared tuples despite reversed maxima. Recover outside sources, justify query equalities at names and expose successor Eq pivots hidden beneath larger root or query residues. | [F24](specs/F24-owl-classification/SPEC.md#item-804s-departures-from-the-journals-rules), [F24 Outcome](specs/F24-owl-classification/SPEC.md#outcome) | M | High |
| 1465 | **The at-most rule's equality cost on the generated sets.** Against item 1229's baseline, 130 formerly correct configurations of the generated at-most set and 218 of the qualified set exceed the work bound with rooted counting. With the at-most rule at individuals off, all 130 and 214 of the 218 finish with HermiT's answers. Within two batches of item 1232, keep the disjunctive equality clauses that Pred brings from the root from multiplying and recheck these configurations against HermiT at the same bound. | [F24](specs/F24-owl-classification/SPEC.md#item-1232-repeated-replay-and-ground-counting-products) | M | Medium |
| 1466 | **A fixture that needs the kept unit-edge replay.** Item 1232 leaves out the replay of clauses over an earlier edge when a new unit adds no premise for their needs. Its control, which replays none of those clauses, gives no checked answer that differs from HermiT's in 139,974 gate attempts, of which 135,708 parse, and leaves no context open on the 60 smallest inputs it reaches. Build an ontology on which the control fails, so that a test separates the kept replay from the replay left out. | [F24](specs/F24-owl-classification/SPEC.md#item-1232-repeated-replay-and-ground-counting-products) | S | Low |
| 1467 | **Least choices in contexts that promote to the root.** A hypothetical successor with an empty core derives every choice of a ground at-most product, because a conclusion with an empty body and constants alone goes to the root. Prove that such a context may leave out a choice that contains another, or find the case where it may not. A candidate that pruned there finished a1002392 and q2002589 of the generated sets within the counting bound. | [F24](specs/F24-owl-classification/SPEC.md#item-1232-repeated-replay-and-ground-counting-products) | S | Low |
| 1576 | **The comparison cost of waiting ground choices.** Item 1232 compares up to 4,096 waiting choices of a ground product pairwise, and no work bound counts the comparisons. On a constructed product of 4,096 choices that contain none of each other, one product took 844 ms with pruning against 1.74 ms without on Boat, while the four qualified answers that the rules gained need the pruning. Within two batches of item 1232, bound the comparisons, for example by charging them to the work bound, by a smaller wait, by a subsumption index over the waiting choices or by streaming once comparisons leave nothing out, and recheck the gained answers, the synthetic product and the generated sets on an Intel host. | [F24](specs/F24-owl-classification/SPEC.md#item-1232-repeated-replay-and-ground-counting-products) | M | Medium |
| 1515 | **Disjunctive discharge and late denial of a deferred ground condition.** Item 1251 recovers a local universal when the discharged premise keeps its ground head maximal. Cover the case in which a residue dominates that head (including a delayed Join if a fixture loses an entailment) and the case in which a denial subsumes the marker after a premise was already deferred. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M | Medium |
| 1516 | **Root returns through a deferred ground condition.** Show that a holder of the condition still gets a root return when it has not announced the deferred head. Cover late arrival and filters on the premises of the return. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M | Medium |
| 1715 | **Remaining universal-property probe overhead on `s2-g2-089` and multi-case fallbacks.** After item 1500, `s2-g2-089` is the only generated fixture out of 426 paired completions on both paths (out of 447 candidate completions) that still uses more conclusions with universal-property cases than on the existing path (292,131 against 253,110 on one and four threads on Boat `bx_eedvgwb6` comparing candidate `crates` tree `dd11a426` against base `99691a71`), and inputs that still require universal-property splitting pay the deeper root or child probe (`s2-g2-142` moves from 366,659 to 448,540 on one thread, `s2-g2-127` from 351,005 to 404,789, and `s2-g2-275` from 299,264 to 417,143). Prune impossible universal-property cases from ground facts already derived during the probe or tune sub-branch fallback triggers to recover that headroom before universal-property cases are enabled by default. | [F24](specs/F24-owl-classification/SPEC.md#item-1500-cheaper-probes-for-universal-property-cases) | S | Low |
| 1540 | **Rooted scheduling gate (`shoi-022` and `part022 p01`)** (absorbs 1425, 1541). Keep `dl603/shoi-022.ofn` and `dl_repair_bounds/shoi-022-merged.ofn` within the 524,288-conclusion bound under weighted rooted scheduling across shared-fact and merge configurations, reduce returned M-return products in the eager merge-only `shoi-022` cell (532,653 conclusions with ~16,000 from M-return), and once `shoi-022` passes, qualify `part022 p01` to complete all 24 matrix cells within the default rooted bound instead of falling back on owned and selection-off cells. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M | Medium |
| 1625 | **Factor sparse object keys whose pair encoding fits (and keys past the pair limit)** (absorbs 1626). A key keeps the pair encoding whenever the pair encodings of all keys fit, even where factoring is faster. On Boat `bx_azx7qhs7` the sparse two-property key with 48 names takes 160 to 380 ms and 390 to 460 MiB of peak RSS with pairs and 14 to 18 ms and 22 MiB factored, with HermiT's taxonomy in both. The dense paired family finishes with pairs only through 21 names, so one family does not set a size threshold. Find a signal that a key's class has few named instances, or a measured bound on the factored work, before moving such keys. Verify exact answers and bounded decline for factored attempts on object keys past the pair limit separately from sparse keys within the cap. On `bx_azx7qhs7`, the 64-name case grew from under 2 ms at `e45808db` to about 245 ms and 136 MiB with 1545, and bounded and mixed cases added up to 1.3 s. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M | Medium |
| 1323 | **The scans that item 1280's meter does not read.** Item 1280 meters the reads of the marker repair's preparation and of Hyper's, Join's and the root fact offer's premise lists, but other Tier D scans still read between two checks without the meter. These are Pred's premise lists in the root, the pruning of the products of the other rules and of the unions of one step of a product, the scans of the equality split and merge, Join's head lookups, the universals over role atoms in Hyper and in the role rule, the moves of universals to and from constants, the registration of a context with the root, Hyper's restriction and copy of its fixed premise alone for a conjunction or an existential restriction, Hyper's materialization of the head atoms of a multi-head ontology clause, the root fact offer's list of constants and the sort, deduplication and delivery of its destinations, the library sorts of a product list's sides, of an assembled clause's literals, of the offer's destinations and of the marker pass's successors of a context and registrations of a literal, the diagnostic's lookup of an assembled clause's whole head among the root's promoted facts, and the copy of a returned clause that M-return takes before it admits its lists. Give them the meter, extend item 1280's harness to them, and keep the counts of derived conclusions unchanged. | [F24 Outcome](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 1510 | **Stop latency of an activation without a root.** An activation of a run that has neither a root nor named-domain rules checks for a stop of the run after every 4,096 conclusions it applies, so it can apply and store up to 4,096 conclusions after a deadline, a cancellation or a refused bound. In a run in steps, an activation whose own count passed the bound also applies the rest of its batch before it gives way. Item 1260 ends a rooted activation at the first conclusion after a stop. Measure that check per conclusion on the EL and Horn benchmarks before adopting it here, and give the stepped case a test of the bound that has no side effect and that an adaptive bound cannot disarm afterwards. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Medium |
| 1261 | **Charging of the lazily made context state.** The extra state of a context and its Tier D state are made on first use and are not charged to the memory budget when they are made, so a run that makes them in many contexts passes its budget before the retained-memory check after the saturation finds it. Charge them as they are made, or count them in the allowance for a new context. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 1278 | **Precision and speed of the coverage pass.** The syntactic modules over-approximate, so `irl1` lists `S` as incomplete although its answer is exact, and an extension of a class walks the modules of classes already found clean, so a deep hierarchy reaches the work bound and leaves its lower classes incomplete. Try atomic decomposition or watched locality conditions, measured on GO and ChEBI lite with the EL-only rules. | [F24](specs/F24-owl-classification/SPEC.md#completeness-for-the-whole-ontology) | M | Medium |
| 1301 | **Assertions proven harmless to a terminology-only classification.** A classification of the terminology alone counts every assertion with logical content as left out, even one that cannot change an answer, such as a class assertion over a terminology without nominals or disjointness. A sound test that such assertions cannot make the ontology inconsistent or reach a class through a nominal or the universal property, checked against HermiT on hand-written cases, would let those runs stay complete. | [F24](specs/F24-owl-classification/SPEC.md#completeness-for-the-whole-ontology) | S | Medium |
| 1302 | **SWRL triples read as assertions by the transformations.** A classification counts the triples of a SWRL rule as unmapped, including those the terminology reads when the ontology declares a SWRL predicate an annotation property, so it answers incomplete and a strict run refuses. The transformations of a chained command, such as `reason`, `reduce` and `materialize`, count a rule's atom lists as unmapped but read its SWRL triples as assertions about anonymous individuals, as item 970 describes, or as annotation assertions under such a declaration, so a rule without an atom list, such as a `swrl:Imp` typing alone, reads as assertions there. Until item 970 reads them as rules, count those triples as left out in the transformations too while keeping them in the written document. | [F24](specs/F24-owl-classification/SPEC.md#classification-with-the-assertions-by-default) | S | Medium |
| 1327 | **The Horn share after the counting bound.** A rooted run asked to count that passes its counting bound starts again without counting and leaves out the Horn axioms that need counting, such as functional properties, while it keeps its disjunctive axioms. A run without the option gives an ontology with individuals to the Horn rules, which take those axioms, so this run still trades the share that item 1286 keeps in a run not asked to count. Counting is the default since item 896, so decide whether this run gives the axioms to the Horn rules, and check it against HermiT on the `dl603` fixtures. | [F24](specs/F24-owl-classification/SPEC.md#nominals-in-the-disjunctive-rules) | S | Medium |
| 768 | **Data restrictions in the disjunctive rules.** An unrooted run without counting whose Tier D gate fails only for its data properties, or whose Tier D would leave data axioms out, starts again with every data component on the datatype checker. Tier D then takes its data restrictions as checker atoms with the valid clauses of each component, as the [F24 Outcome](specs/F24-owl-classification/SPEC.md#outcome) describes. The remaining part of this item is the acceptance evidence. Run the census tool on the 61 files that the design names before and after, check the files that become complete against HermiT, and time the probe and the attempt on a quiet Intel host. Items 1385 and 1386 extend the data attempt to rooted runs and to runs that count. Item 1596 covers reuse across data edits. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M | High |
| 1550 | **Ground key clauses in the rooted calculus.** Compile supported data and mixed keys directly to clauses over pairs of constants. Prove their interaction with selection, promotion and equality, and compare their work with the connector-role reduction. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | M | Medium |
| 1551 | **The Kepler16b enumeration probe.** Prove that an instance of the enumeration cannot differ from every listed member in the full OML closure. Compare the consistency verdict with HermiT once the rooted run can take the closure, whose inverse and functional properties need the Nom rule of item 1283. | [F24](specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models) | M | Medium |
| 1552 | **Data keys with general witnesses.** Decide keys whose properties require values from ranges with several members or outside explicit literal restrictions. Check the possible shared values across case splits and the datatype checker's bounds. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | L | Medium |
| 1748 | **Horn runs within the default memory budget.** Qualify `ore_ont_1194` Tier D chain selection after the DL routing and OBO Horn repairs. Separately bring its 86,484 Horn self-existentials and 9,559 eager unfolding nodes within default memory under item 693. The previous run exceeded 3.4 GiB. Retain the [three deferred-state controls](specs/F24-owl-classification/SPEC.md#horn-memory-controls) and the [fallback behavior](specs/F24-owl-classification/SPEC.md#deferred-states-of-the-horn-rules). | [F24](specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback) | L | Medium |
| 1750 | **Bounds that decline for constructs outside the datatype checker.** The lower and upper bounds for a datatype without a definition, a literal of a datatype outside the OWL 2 datatype map and a `pattern` facet settle `ore_ont_1270`, `ore_ont_9600` and `ore_ont_12955`. They decline when an axiom tells two such values or patterns apart: two such literals of one functional property, such a literal under a range that its reading as a string breaks, a pattern in a negative position and two patterns on one functional property. Give the checker data constants whose value is open and an automaton for XML Schema regular expressions, so that these cases are decided without a pick. A kept ontology with such a construct classifies from nothing after every edit, and its kept reads of data property values read the lower bound's contexts, which hold some value where the ontology asserts such a literal. An ontology whose bounds decline pays for their runs before its own, so measure that cost on the inputs that decline and stop a bound at the first axiom its run leaves out. Compare the three settled inputs with HermiT, as they are compared with Konclude. | [F24](specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker) | M | Medium |
| 1596 | **Reuse of a data attempt across data edits.** Qualify reuse in the module-scoped incremental DL work. Confirm that unchanged contexts survive clause renumbering after a checker component changes and that edit sequences match fresh runs. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | M | Medium |
| 1597 | **Kept Horn contexts beside a probe that refuses for the EL part.** A run kept by the Horn rules whose probe refuses a data attempt for what its interner holds starts again from nothing when the interner may hold an earlier Horn normalization, unless the axioms alone refuse the attempt. A run whose EL part itself holds a self restriction, a nominal or a top property gives the same refusal after the restart, so each edit, even one inside OWL 2 EL, now classifies from nothing where it kept the contexts before. Remember a refusal that a new interner confirms until an edit can remove its cause, argue that it stays sound, and test edit sequences against a fresh run. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | S | Medium |
| 1451 | **Fit ore_ont_12107 under the counted work bound.** With counting and an explicit limit above 1.4 million conclusions the file leaves no axiom out and gives HermiT's taxonomy. The default counted limit falls back and leaves 14 axioms out. Reduce the work of the counted run and keep its complete taxonomy under the default limit. | [F24](specs/F24-owl-classification/SPEC.md#diagonal-role-atoms-in-tier-d) | S | Low |
| 1745 | **Horn bounds for remaining open terminologies and early decline.** Guarded Horn bounds and the SROIQ(D) tableau still decline when large terminologies hit the memory ceiling or exact-2 cardinalities before closing, as on `ore_ont_4669`, `ore_ont_15695` and `ore_ont_7646`. Compare the settled inputs with HermiT and re-run the published ORE 2015 DL sweep against both Konclude and HermiT before updating published figures. Stop a round at the first inconsistent bound that no other pick can repair and skip rounds that the initial lower bound shows cannot help, so declining runs avoid redundant Horn work. | [F24](specs/F24-owl-classification/SPEC.md#assigned-picks) | L | Medium |
| 1556 | **Poll the construction of the Tier D index.** `DlIx::new` scans every expression, clause and counted row and sorts its tables without a cancellation check, so a very large normalized ontology can pass its deadline there. Poll and charge those passes as the rest of Tier D does. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | S | Low |
| 1565 | **Index the backward pass of conditional contradictions.** Bounded conditional clause searches, body-posting charges, unpublished-tail cancellation tracking and redundant minimum-guard collapse have shipped (`9d1de5ea9`). Measure whether the empty-head backward subsumption scan on `ore_ont_9663` remains material, and if so index body literals with matching memory admission and exact deletion. | [F24](specs/F24-owl-classification/SPEC.md#item-1525-anchored-conditional-contradictions) | S–M | Low |
| 1670 | **Fit sriq-010 under the counted bound with per-holder witnesses.** A run without the root that counts a loop gives each minimum's holder its own witness terms. On sriq-010 that run takes every axiom but needs 526,240 conclusions, past the default bound of 262,144, so it classifies again with the witness classes and gives the earlier answer after about 385 ms instead of about 10 ms in approximate development measurements on a Boat worker. Drop the pair equalities that a unit witness inequality already refutes when the at-most rule builds its product, or qualify the number order for these witnesses, then measure sriq-010 and sriq-041 again. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M | Medium |
| 663 | **Literals the EL classifier cannot compare and chains through the top property.** Integer, decimal and rational values compare exactly at arbitrary precision under controlled construction and retained-storage accounting, XML literals compare by their exclusive canonical form, and two-link OWL 2 EL property chains ending in `owl:topObjectProperty` derive their named-domain consequences by default while explicit EL-only mode stays unchanged. Broader composition through the top object property, ill-typed literal inconsistency, XML literals whose canonical form passes its size bound and datatypes outside the supported map remain incomplete and their axioms are reported as used in part. Complete those cases so that no OWL 2 EL axiom is used in part. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S–M | Low |
| 1365 | **Incremental EL index and assertion edits.** Extend EL edit and dependency coverage, bound allocations and reuse coverage decisions where safe. Compare against F24’s structural and fresh-run oracles, and measure ontology-handle, first-edit and fresh-run costs under the [shared incremental checklist](#shared-acceptance-and-ownership). | [Acceptance and evidence](specs/F24-owl-classification/SPEC.md#incremental-classification-checks), [F24](specs/F24-owl-classification/SPEC.md#outcome) | M–L | Medium |
| 685 | **`--server` for the ROBOT-compatible commands.** `sparkles ontology reason`, `reduce`, `relax` and their chains read a file or a database directory. Reading the ontology of a dataset on a server, with `--server` and `--dataset`, needs every axiom over HTTP, such as by paging `/$/ontology/{ds}/axioms` with the assertions, and writing a result back needs an edit of the dataset. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 687 | **`reason --prevent-invalid-references`.** ROBOT checks the axioms for references to deprecated and dangling entities before it reasons, logs them and fails with `--prevent-invalid-references true`. `sparkles ontology reason` accepts `false` and refuses `true`. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 688 | **ROBOT's figures for `reduce`, `relax`, `materialize` and the chains on the benchmark host.** The ROBOT workflows comparison takes `robot reason` from the benchmark host and `robot reduce`, `relax`, `materialize` and `reason relax reduce` from one run on a loaded laptop. Run ROBOT 1.9.11's commands on the benchmark host with the same files and rounds as the Sparkles commands, compare their outputs axiom for axiom with the Sparkles outputs on GO, ChEBI lite and an ORE 2015 EL sample, including each option, and replace the laptop figures. For `materialize` this covers regulates on GO, every property on GO, ChEBI lite and the ORE sample, and the chain `reason materialize reduce`, whose outputs are compared with ROBOT's only on part of and has role. | [EL results](benchmarks/el-classification/RESULTS.md#robot) | S | Low |
| 691 | **`reason --reasoner emr`.** ROBOT's `reason` with the expression materializing reasoner also asserts the direct superclasses `ObjectSomeValuesFrom(p C)` for every object property, as `materialize` does with no term. `sparkles ontology reason` accepts `emr` with a warning and asserts named superclasses only. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S | Low |
| 458 | **Resource catalog (Wave G tail).** Verified credentialed ingestion, resumable downloads (`1390`), persistent manifests (`1391`, Reader 14), search/OLS4 licence gates (`1470`) and vocabulary lock-bump proposals have landed in `E5`; Graph Store licence check Intel latency (`1472`) remains open. Automatic remote mirroring, catalog monitoring, X18 fragment composition, offline copy licence gates (`1471`) and Croissant export (`526`) follow in Wave G. | [C30](specs/C30-resource-catalog/README.md) | L | High |
| 1471 | **Licence gates for offline repository copies.** Repository copies have no catalog association and do not check Phase 2 manifests retained in backups. Give copies a way to resolve the applicable catalog terms and check every selected backup before transfer. | [C30](specs/C30-resource-catalog/SPEC.md#licences) | M | Medium |
| 1472 | **Confirm Graph Store licence check latency on Intel.** Time named-graph GETs with empty and populated catalogs, one retained source manifest and about 128 retained manifests. Compare the pre-525 base `a599af6a` against the item 525 revision on one Intel worker with release binaries. | [C30](specs/C30-resource-catalog/SPEC.md#licences) | S | Medium |
| 526 | **Croissant export of the resource catalog.** ML consumers read dataset metadata as MLCommons Croissant, and the catalog describes itself only in DCAT 3. | [C30](specs/C30-resource-catalog/SPEC.md#description-in-dcat-3-prov-o-spdx-vann-and-void) | S | Low |
| 459 | **Checks and protected merges (v1 `F1`/`F5` surfaces, tail in Wave G).** Merge requests (`1139`), preview verdicts (`1375`), lint checks (`1138`), managed runs-graph registration (`1378`) and configurable gate bounds (`1455`) have landed in `E6`. CLI/MCP/binding controls (`1376`) and UI controls (`1456`) remain in `F1`/`F5`; gated replays (`1377`), graph-restricted MCP merges (`1457`), assertion-aware checks (`1163`) and conservativity gates (`1730`) follow in Wave G. | [C31](specs/C31-checks-and-protected-merges/README.md) | L | Medium–high |
| 1376 | **Gate management outside HTTP.** Required gate suites, their run records and overrides are managed through the HTTP API and the Rust library. Add them to the CLI, the MCP tools and the Python, Node, JVM and C bindings, with the same administrator checks for an override. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | S | Medium |
| 1377 | **Gated replays.** A replay into a branch that requires gate suites is refused, since the gate judges one merge commit. Run the gate on the final state of a replay before its first commit lands, or on each replayed commit, and record the runs. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | S | Low |
| 1456 | **Gate controls in the UI.** The UI shows a gate refusal as a write-guard refusal and has no view of a branch's required suites, its run history or an override. Add them to the merge and branch pages. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | S–M | Medium |
| 1457 | **Gated merges for graph-restricted MCP callers.** An MCP caller limited to some graphs or triples may merge its own scratch branches, but not into a branch that requires gate suites, since the gate judges the whole candidate and writes a record the caller cannot see. Define what such a caller may learn of the verdict and write the record with narrow internal authority. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | S | Low |
| 1163 | **Assertion-aware unsatisfiable-classes check.** The gate's `chk:UnsatisfiableClassesCheck` classifies the terminology and leaves out assertions, so a contradiction among individuals is left to the diagnostics checks, which cover the contradiction patterns they support, and to SHACL checks with a corresponding shape. Add an opt-in mode that classifies the assertions of the selected graphs too, with a memory bound on the assertions it holds. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#candidate-phases) | S | Low |
| 1239 | **Exact admission for further planner storage.** Under a checked source, some plan storage is admitted with a conservative allowance instead of its exact size, so a checked plan can be refused while its real use is still within the source's allowance. The item admits that storage at its exact size and keeps the existing refusal tests passing. | [C31](specs/C31-checks-and-protected-merges/SPEC.md#candidate-phases) | S | Low |
| 460 | **Git sync and remotes.** This parent indexes two-way server remotes over RDF Patch after 45, 66 and 74, and the 1601–1604 import follow-ups. The F25 Outcome records the shipped serialization, export and ref import modes. | [F25](specs/F25-git-sync-and-remotes/README.md) | M–L | Medium |
| 1601 | **Per-dataset Git sync repository roots.** Every repository under `serve --git-sync-root` is visible to each dataset administrator who configures a remote. Let the operator map datasets or tenants to their own roots, so one server can host tenants whose repositories stay apart. | [F25](specs/F25-git-sync-and-remotes/README.md) | S | Low |
| 1602 | **Streaming net change for Git imports.** An import holds the tracking branch's quads and the repository's tree in memory and canonicalizes both, about three copies of the larger. Compare graph by graph against the manifest's checksums, read only the changed graphs and canonicalize only blank-node partitions that changed. The fast-forward check also keeps one entry per logged change where the change log supplies its history, so bound or fold that staging too. | [F25](specs/F25-git-sync-and-remotes/README.md) | M | Medium |
| 1603 | **Rate limits for Git sync webhooks.** A signed delivery makes at most one run, but a sender that holds the secret can push without limit, and each run fetches and canonicalizes the branch. Limit accepted deliveries per remote and coalesce queued runs of one ref into the newest. | [F25](specs/F25-git-sync-and-remotes/README.md) | S | Low |
| 1604 | **Git sync on cloned and restored datasets.** Backups and clones do not carry `git-sync.json`. The first commit of a clone holds its data, and a restore's first commit may hold data or be unreadable, so Git sync refuses to start a tracking branch there. Decide whether the file travels with the dataset, and give such a dataset an empty base for its tracking branches. | [F25](specs/F25-git-sync-and-remotes/README.md) | S | Low |

## Tier 4: worth doing, not urgent

This tier has four groups. The workstreams hold later capability work with a primary
spec each, the features are user-facing work, the performance follow-ups investigate
measured costs and planner losses, and the graph-interaction UI finishes a set of canvas
features.

### Workstreams

Each workstream has a primary spec that lists its candidate phases. A phase gets its own
numbered item when it is ready to start.

| # | Item | Spec | Size |
|---|---|---|---|
| 463 | **Analytics library.** Use item 8's Graphalytics results and projection fixtures to select the first missing F14 operation. Give CSR layout, other algorithms, commit comparisons and F26–F28 extensions their own measured gates. Incremental results follow 456. | [F14](specs/F14-graph-algorithms.md#analytics-library-workstream) | XL |
| 464 | **Search depth.** Qualify sparse retrieval before multi-vector scoring. Evaluate SSD-scale traversal with existing product and binary quantization, fusion beyond RRF, facets, synonyms and suggestions. Items 34 and 35 own packed vector modes and fielded documents. | [F04](specs/F04-vector-search.md#search-depth-workstream) | L |
| 465 | **Interop and query surfaces.** First qualify bounded Arrow results and IPC with DuckDB and Polars. Require workloads for HDT and archive inputs, SHACL 1.2 Core, GraphQL extensions, HTTP transactions, SQL and proxy phases. Stage GQL and Bolt after the projection decision in 1334 and tie Bolt to item 20. | [Spec index](specs/README.md#interop-and-query-surfaces) | XL |
| 466 | **Security and audit.** Reads, writes and tool calls have no audit stream, and personal data cannot be erased from history and backups. C34 adds both with field-level encryption and PII detection, and C09, C12 and F11 gain attribute conditions, deny rules, local user management and further key providers. | [C34](specs/C34-audit-and-erasure/README.md) | L–XL |
| 467 | **Operations and streaming.** Scope query logging and per-statement statistics under a bounded observability contract and verify per-principal admission separately. Broker delivery must preserve commit replay identity across restart and acknowledgment. Build recurring stored queries on the delivered C26 durable-jobs substrate. | [C01](specs/C01-observability-and-budgets.md#operations-and-streaming-workstream) | L–XL |
| 468 | **Developer ecosystem and UI.** Verify Python remote parity and scoped Explore browsing independently. Gate plugin discovery and API design on a named consumer. Qualify registry publication as a separate release step. | [P01](specs/P01-python-bindings.md#developer-ecosystem-and-ui-workstream) | L |
| 1223 | **Formal verification.** Select one protocol invariant and specify its state bound, reference oracle and failing trace. Gate later bounded code checks and mechanized proofs on that model. Item 1220 retains the rooted selection proof. | [X20](specs/X20-formal-verification/README.md) | L–XL |

### Features

| # | Item | Spec | Size |
|---|---|---|---|
| 612 | **Node-level alternatives in forms.** Forms offer `sh:or` and `sh:xone` only when every alternative is a value shape without paths. An alternative with its own property shapes, as in an address that is either postal or electronic, is not shown as a choice of sub-forms. Build the sub-form choice, check the chosen branch in the browser and keep saves atomic. | [U02](specs/U02-shape-driven-forms/SPEC.md#outcome) | M |
| 613 | **Nested values through complex paths.** A field whose path is a sequence, alternative or repeated path is read-only, and the nested model refuses when such a field declares `sh:node` instead of reading its children. Edit the values where the path names one triple to change, and admit the path's producer before it runs. | [U02](specs/U02-shape-driven-forms/SPEC.md#outcome) | M |
| 614 | **Blank-named graphs and model-source admission in forms.** The nested model refuses when a visible value sits in a graph named by a blank node, because the form's graph members are IRIs. Represent such graphs, and bring source-shape parsing and prefix metadata under the nested model's preparation allowance. | [U02](specs/U02-shape-driven-forms/SPEC.md#231-nested-read-models-in-the-rust-library) | S–M |
| 615 | **Remaining target producers in form checks.** Form checks refuse graph-reading target filters, the other target-node expression producers, property functions, computed predicates and indirect SPARQL dependencies before they run. Give each a bounded localization so that checks of shapes that use them complete. | [U02](specs/U02-shape-driven-forms/OUTCOME.md#bounded-affected-target-checks) | M |
| 1741 | **Literal value equality in the OWL 2 RL reference.** Sparkles states the canonical form of each literal value of a key, an inverse functional property or a literal `owl:hasValue`, which is `dt-eq` with `eq-rep-o`, and the Nemo reference program leaves `dt-eq` out, so an input with such a value in another form gives facts on Sparkles' side only. Add the canonical forms to the reference, through `rl_terms.py`'s description of each literal, and run the aligned comparison again. | [F23](specs/F23-reasoner-core/SPEC.md#literal-value-equality), [reference](benchmarks/reasoning/README.md#the-owl-2-rl-reference) | S |
| 995 | **Spatiotemporal index and kinematic functions.** Queries that join observations near each other in space and time have no index over geometry and valid time together, since G01 indexes geometry alone and C27 adds no temporal index. Add a versioned index over a geometry and its validity interval that answers distance-and-interval joins and nearest neighbours at a time, and SPARQL functions for speed, bearing, interpolation between timed positions and the closest point of approach of two tracks. | [G01](specs/G01-geosparql.md#outcome), [C27](specs/C27-valid-time-profiles.md#outcome) | L |
| 996 | **Sustained small-write ingestion under read load (quiet-host qualification).** Opt-in `Sparkles-Write-Source` ordered per-source appends, `503 write-backpressure` with `Retry-After` and reserved initial query-pool reader headroom have landed in `E1` Part 1. Measure sustained timed-observation feeds at fixed rates with concurrent readers on a quiet Intel host alongside `600`. | [X16](specs/X16-storage-consolidation/README.md) | S |
| 997 | **Moving windows and expiry of observations.** An incremental view cannot keep only the observations of the last few minutes, and C27's expiry integration under item 341 removes records without maintaining views over a moving horizon. Let a view or a rule program declare a valid-time window, retract observations that leave it as time advances, and keep optional summaries of what expired. | [F13](specs/F13-incremental-views-and-provenance.md), [C27](specs/C27-valid-time-profiles.md#outcome) | M |
| 998 | **Uncertainty on claims and scored associations.** C25 claims carry no measurement uncertainty or association probability. Represent a position's error region, a classification's confidence and a candidate identity link's score with standard vocabularies, and give queries, SHACL and rules functions and thresholds that read them, so that an application can propose, accept and reverse scored identity decisions. | [C25](specs/C25-evidence-and-assessments.md#outcome), [A01](specs/A01-shared-entity-representation/README.md) | M |
| 999 | **Latency of rules over a moving window.** Rule programs are measured on batch changes, not on a continuous feed. Measure the time from a write to an updated rule conclusion for SHACL-AF, Jena and OWL RL rules over item 997's windows while item 996's feed runs, set a latency target from item 1000's workload, and remove what stands in its way after items 837 and 958. | [F23](specs/F23-reasoner-core/SPEC.md) | M |
| 1000 | **Sensor-fusion acceptance workload.** Build an application-level fusion profile on A01, C25 and C27 outside the engine. Load a public AIS archive with simulated radar and camera tracks of the same vessels, propose and review identity decisions between tracks, and write rules for identity conflicts, gaps in AIS reports and rendezvous. Use it as the acceptance workload of items 995 to 999, and record each engine gap it finds as a roadmap item. | [A01](specs/A01-shared-entity-representation/README.md) | M |
| 1289 | **Date-times with fine fractions of a second read as ill-typed.** `datatypes::lexical` checks `xsd:dateTime` and `xsd:dateTimeStamp` through a parser that refuses more than eighteen fractional digits of a second, which XML Schema 1.1 allows, so the DL check and the EL lattice treat such a literal as ill-typed. Check these lexical forms exactly, as the datatype checker of items 768 and 972 does, and give the EL lattice an exact value for them. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | S |
| 1290 | **Language tags of `rdf:PlainLiteral` checked by the `xsd:language` pattern.** The lexical check of `rdf:PlainLiteral` accepts tags such as `x` and `en-a`, which match the pattern of `xsd:language` and fail the grammar of BCP 47 that RDF language tags follow. Check the tags against BCP 47, as the datatype checker's `bcp47` module does, so that the datatype checker and the DL check read the same literals as tagged strings. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | S |
| 1303 | **Data axioms beside one axiom that needs case analysis.** One object axiom that needs case analysis sends an otherwise eligible ontology whose data properties occur only in axioms outside OWL 2 EL to Tier D. Items 768, 1385 and 1386 take those data axioms. A data attempt can retain supported axioms beside standalone string-pattern exclusions. Let the Horn share keep its supported data axioms beside Tier D when other refusals still decline the data attempt. See also item 1286. | [F24](specs/F24-owl-classification/SPEC.md#the-datatype-checker) | M |
| 1475 | **Disjoint-union consequences beside data assertions.** The `dl603` fixture `mixed-038` omits `C0 ⊑ C3` and `C4 ⊑ C3` when classification excludes `DisjointUnion(C3 C0 C4)`. Axioms about individuals in this fixture are data assertions. Preserve the two consequences and match HermiT, accounting for the routing between Horn and Tier D that items 768 and 1303 cover. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S |
| 975 | **openCAESAR's closed-world cardinality check.** openCAESAR's `owl-reason` reports an instance of a class with a told minimum, exact or existential restriction that has fewer entailed values than the restriction asks for, which a consistent ontology allows, and its JUnit report shows the violation as a failure of the input ontology's consistency test. Offer the check over the classifier's entailed types and values, with a report that owl-reason's JUnit consumers can read. | [F24](specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models) | S |
| 976 | **owl-reason's entailment outputs.** `owl-reason` writes the subclass, inverse and subproperty, type, property value and `sameAs` entailments of one DL run as ontologies that import the input, with the reflexive statements and declarations that the [F24 outcome](specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models) lists. `ontology reason` writes subclass and type entailments, and OWL RL materialization writes property values without the DL types. Write the seven kinds from one run as named graphs that a Fuseki-style load reads. | [F24](specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models) | M |
| 977 | **OML import.** Read the OML textual syntax through an XML catalog, map it to OWL as openCAESAR's adapter does and add a vocabulary bundle's disjointness closure, so that an OML project loads into a dataset without the Gradle pipeline. | [F21](specs/F21-ontology-api.md#outcome) | M |
| 1020 | **Bare namespace IRIs in Jena rule prefixes.** The rules file that openCAESAR's `oml2owl` writes with `generateRules` gives its prefixes as `@prefix oml: http://opencaesar.io/oml#`, without angle brackets, which Jena's rule parser reads and Sparkles' refuses. With the brackets added, `sparkles infer --rules` derives exactly Jena's facts from it. Accept a bare namespace IRI in `@prefix` as Jena does. | [F24](specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models) | S |
| 536 | **Model catalog and billing reconciliation.** Model limits, capabilities and prices are declared in each provider's configuration. Fill unset limits and capabilities from a provider's models endpoint where it reports them, such as Anthropic's `/v1/models` with its input and output limits, effort levels and structured output support, and warn before a deprecated or retired model is used. Prices have no provider API, so add an optional price source with its name and fetch date on every estimate, while explicit configuration wins. With an administrator key, compare the server's daily usage and estimated cost with the provider's cost and usage reports. | [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md#34-providers-keys-privacy-and-cost) | M |
| 6 | **Ask benchmark and cheap-tier evaluation** (absorbs 595, 597, 599, 655, 1317). Multi-domain, agent-memory and agent-context Ask evaluation packs and compact lossless-CURIE schema prompts are available. Complete evaluation across local and OpenAI-compatible models, pinned `gemini-4-neon` and `gemini-4-hydrogen` runs, the held-out Opus 5.5 baseline on the 150 QALD-9-plus questions, independent-role evaluation and LC-QuAD 2.0 (after a full Wikidata load). Build harder synthetic validation sets whose rankings agree with QALD-9-plus, evaluate smaller grounding predicate and candidate lists as a cost lever, and identify generic improvements that lift cheap-tier models (Haiku 5.5 and GPT-6 Luna) to at least 105 of 150 (70%) on held-out QALD-9-plus. Require maintainer approval and a spending cap before paid runs. | [C18](specs/C18-natural-language-questions-and-ingest/OUTCOME.md#roadmap-follow-ups-2026-10-12), [Benchmarks](benchmarks/natural-language/RESULTS.md#ask-on-the-cheapest-models) | M |
| 28 | **Query by example and search phrases.** First compare an Explore selection on a named dataset with a SPARQL oracle. Adopt a second search input only after a supported stored-query phrase grammar and ambiguity behavior pass the same oracle. | [U03](specs/U03-query-by-example.md) | M |
| 20 | **openCypher,** with a pure-Rust Cypher and GQL parser compiling into Sparkles' unified algebra, `GQLSTATUS` diagnostics, `EXPLAIN` bound to the prepared physical plan, graph algorithms as procedures and LDBC SNB as acceptance. This item belongs to the additional query languages capability and is outside the completion path of paths and graph algorithms. | [F01](specs/F01-cypher.md#roadmap-follow-ups-2026-10-12) | L–XL |
| 26 | **Local models.** Select the first runtime extension by a measured deployment need. Qualify GPU execution, ONNX, GGUF, reranking and cross-process model sharing as separate optional extensions. | [F12](specs/F12-local-embeddings.md#roadmap-follow-ups-2026-10-12) | M–L |
| 344 | **ChatGPT-plan model access.** Require supported Responses API access and a named deployment before integration. Define unsupported-account behavior, account-bound credentials and refresh, usage limits, spending and data controls, and explicit provider selection. | [C28](specs/C28-chatgpt-model-access.md) | M–L |
| 29 | **Rendering very large graphs.** Phase 3 adds server layouts, the binary transfer format and GPU frame-rate tests. | [U06](specs/U06-large-graph-rendering.md#outcome) | M |
| 30 | **Notebooks stored in the dataset.** First replay a pinned answer in an ordinary client notebook. Persist notebooks only for a demonstrated workflow with explicit ownership and reproducible revision semantics. | [U05](specs/U05-notebooks.md) | M |
| 31 | **Data-quality timeline and schema diagram.** Validation overlays are available. Per-commit quality history, backfill and the schema diagram remain planned. | [U07](specs/U07-data-quality-and-schema-diagram.md) | M |
| 32 | **Parameterized reusable plans.** Use X10 as the shared contract for Rust and bindings. Verify typed parameters, planning reuse and rebinding on a new authorized snapshot. | [X10](specs/X10-reusable-query-plans.md), [P01](specs/P01-python-bindings.md#roadmap-follow-ups-2026-10-12) | L |
| 36 | **Batched updates and commit triggers,** including the C23 writer that graph algorithms use and generation-scoped sidecar overlay write-back for bulk algorithm and maintained-analysis outputs without rewriting immutable storage segments. This item belongs to the batched updates and triggers capability. | [C23](specs/C23-batched-updates-and-triggers.md) | M |
| 37 | **GraphQL completion.** Child queries seeded with engine IDs, per-parent top-k, nested connections, the UI/schema editor and persisted queries with their MCP controls remain. Subscriptions are deferred until a workload asks for them, and then use F13 as a live query. Mutations retain their separate scope decision. | [C03](specs/C03-graphql/OUTCOME.md#roadmap-follow-ups-2026-10-12) | M |
| 1349 | **An HTTP route for the SERVICE cache setting.** A dataset's `service-cache.json` sets the disk tier and the time to live, which library users change with `Store::set_service_cache_settings`. Add `GET`, `PUT` and `DELETE /$/service-cache/{ds}` under `admin`, with the disk tier's bytes and entries in the dataset statistics. | [G10](specs/G10-service-enhancer.md#slices-functions-disk-and-parallel-requests) | S |
| 1340 | **Metrics for the SERVICE cache and its requests.** Add the series that G10 sketches, the cache's hits, misses, entries, bytes and capacity per dataset and the requests and their seconds per endpoint host, bounded by `--metrics-max-datasets` and a cap of 100 hosts. OpenTelemetry follows the same names. | [G10](specs/G10-service-enhancer.md#roadmap-follow-ups-2026-10-12) | S |
| 1341 | **Remaining stalled-download cancellation qualification.** In-flight `SERVICE` request interruption on cancellation has shipped (`732001436`). Qualify stalled `imports=fetch` download cancellation separately and add any remaining loop or parallel-wave interruption regressions. | [G10](specs/G10-service-enhancer.md#slices-functions-disk-and-parallel-requests), [F21](specs/F21-ontology-api.md#decisions-and-departures-from-the-design) | S |
| 1342 | **Concurrent direct-dispatch `RequestBudget` reservation.** Concurrent SERVICE dispatches that share the same parent `RequestBudget` each see the parent's time left at the moment they start and can together take that much time, because the single-request path snapshots the balance rather than reserving. Reserve a share for each concurrent dispatch so the total cannot exceed the remaining budget. | [G10](specs/G10-service-enhancer.md#slices-functions-disk-and-parallel-requests) | S |
| 1355 | **Stored queries `--server` mode** and the UI's private query list. The local `sparkles queries` command and the Python binding reach dataset-visible queries only. Python does not run stored updates, and the JVM binding binds neither list parameters nor stored updates. | [C16](specs/C16-stored-queries.md#roadmap-follow-ups-2026-10-12) | S |
| 41 | **Embedding input, citations and deployment.** Qualify text input in Similar and retained chunk offsets with citations that resolve after rechunking. Specify NixOS embedding settings with the versioned deployment configuration. | [F08](specs/F08-embeddings-on-write.md#roadmap-follow-ups-2026-10-12) | S |
| 42 | **MCP observability.** Define progress stages, cancellation and tool-result categories with item 27's query instrumentation and the shared telemetry contract. Measure per-tool overhead and test redaction. | [C11](specs/C11-mcp-server.md#roadmap-follow-ups-2026-10-12) | S–M |
| 43 | **Virtual graphs over SQL, Parquet and Iceberg.** Pin one read-only SQL source and mapping, and compare scoped SPARQL answers against Ontop with pushdown, cancellation and source failure. Add Parquet and Iceberg after the F19 source boundary is qualified. | [F19](specs/F19-mappings-and-virtual-graphs/README.md) Phase 2 | XL |
| 44 | **A local-first engine in WebAssembly.** Qualify a deterministic worker with bounded memory and cancellation before branch synchronization. Test offline answer replay and RDF Patch identity preservation and conflicts separately. | [F20](specs/F20-local-first-engine.md) | XL |
| 72 | **JSON query languages and a Datalog query surface.** Gate JSON query adoption on concrete missing constructs and round-trip examples. Scope Datalog queries against the native relation syntax in 839 and verify rule and query round trips separately. | [C24](specs/C24-json-query-languages.md), [F17](specs/F17-query-time-reasoning.md) | M–L |
| 1350 | **Combined write-time validation editor.** The dataset panel displays both guards and edits standalone settings. Let administrators configure both guards in the panel with independent modes, baseline policies and sources. | [G02](specs/G02-shex/OUTCOME.md#guards-schema-sources-and-cli-controls) | S |
| 407 | **Software inventory corpus review and matcher.** The `testsuite/software-inventory/v1` fixtures await independent review before a matcher consumes them, and a test checks their manifest digests. Review the adjudicated outcomes, then build the bounded matcher or remove the unused fixtures. | [A01](specs/A01-shared-entity-representation/README.md) | M |
| 1735 | **Runtime self-diagnostics and container memory headroom.** Reuse bulk-load cgroup v1 and v2 sizing and verify mountinfo and `inactive_file` accounting. After release, qualify one-second peak memory, throttling and Tokio gauges, authenticated profiling, optional tracing and a stuck-stage watchdog. | [C01](specs/C01-observability-and-budgets.md) | S–M |
| 1736 | **Batched multi-pair path pruning and fair variant budgeting.** Share reverse target-distance pruning across `VALUES`-batched `(source, target)` pairs in `SERVICE path:search`, and add opt-in fair variant budgeting across parallel multi-edge families so high-multiplicity edges cannot starve alternate paths. Follows the initial release. | [F07](specs/F07-path-search.md) | M |
| 1739 | **Configuration defaults and admin API compatibility.** Put serve limits in versioned deployment settings and qualify text, spatial and vector API migration separately. Measure stemming and rebuild costs before changing omitted `text.json` `languages` defaults. | [USAGE](USAGE.md#serve-options) | M |

### Performance follow-ups

The measurements behind these items are in [BENCHMARKS.md](BENCHMARKS.md) and the linked
spec sections.

| # | Item | Spec | Size |
|---|---|---|---|
| 1490 | **Recover serial WAL latency for writes without messages (Intel timing gate).** Unannotated fences that fit existing allocated WAL and delta-dictionary bytes now skip extra preallocation promises and volume reservations (`E11`). Confirm native release-build recovery on a quiet Intel host under the `forge` durable commit protocol (including HTTP, indexed cases, deletes and annotation controls) before switching the default writer to Format 6. | [Writes results](benchmarks/writes/RESULTS.md#durable-commit-latency) | S |
| 1293 | **Anonymous individuals that other axioms name.** Item 1281 classifies the axioms with anonymous individuals that the classifier left out, and on four files whose anonymous individuals occur in several axioms, so that they stay individuals of the run, it takes longer. On `atlas` with four threads, 3c7d0eb0 against 0779d666 takes 1.21 to 1.27 times as long on `ore_ont_4510`, `ore_ont_12901`, `ore_ont_14375` and `ore_ont_9654`, 4 to 86 ms more, in the default and the rooted run, while taking their 479 to 3,981 axioms in place of leaving them out. The review fixes after 781da4c8 also cost 16 to 18 ms on `ore_ont_10073` and `ore_ont_5481`, which take 105 to 107 ms against the base's 761 to 775 ms, and 70 ms on `ore_ont_5857` by default. Find whether the individuals' contexts, the Horn rules with individuals or the bounded scan for shared individuals take the time, and whether individuals with the same assertions can share one beyond item 1281's class assertions. | [F24](specs/F24-owl-classification/SPEC.md#anonymous-individuals-and-top-property-inclusions) | S |
| 1237 | **Small costs of DISTINCT on charged buffers.** On `forge`, 62f72e53 against 74f229b9 takes 1.008 times as long on streamed `distinct-two`, 51 µs more, and 1.033 times on streamed `distinct-two-wide`, 1.07 ms more, with every round above 1. Count both queries with `mise run bench:request-insn` and profile the two-column set's insert and growth in `sparql/cursor/distinct.rs` and `sparql/charged.rs`, until a rerun of the same A/B shows no real cost by the end of batch 48. | [X19](specs/X19-charged-buffers/SPEC.md#outcome), [measurements](benchmarks/memory/RESULTS.md#memory-and-disk) | S |
| 1246 | **Persistent map (`PMap`) costs from storage consolidation Phase 5.** On Boat worker `bx_4xarzecx`, the [collection harness](benchmarks/writes/RESULTS.md#persistent-collections-of-the-commit-path) timed `PMap` against `imbl` 7.0.2 and measured slower rounds for single-predicate updates (1.14×, 465 vs 409 ns), adding a predicate among 10,000 (1.16×, 552.5 vs 474.7 ns), unshared random inserts at 10,000 (1.13×) and 1,000,000 predicates (1.60–1.98×), and byte-string control lookups among 10,000 keys (1.039×, 102.4 vs 98.5 ns). Time these cases on `atlas`. If they hold, make `get_or_insert_with` insert and return its path in one descent, reduce plain-map descent and leaf-insert cost, add bottom-up construction from sorted input, retest 16-entry nodes at medium sizes and profile byte-string control lookups before Wave E write-path qualification (2026-12-31). The query half of Phase 5 is tracked under item 1754. | [X16](specs/X16-storage-consolidation/SPEC.md#outcome) | S |
| 1754 | **Current-`main` Intel query-regression ledger (v1 >5% and Stage 5 kept-path core in `D10`, residual sub-5% re-baseline in Wave G)** (absorbs 306, 328, 499, 504, 524, 571, 585, 680, 682, 747, 748, 750, 752, 756, 759, 856, 873, 884, 1063, 1067, 1074, 1088, 1089, 1099, 1160–1162, 1201–1204, query half of 1246, 1252, 1253, 1255, 1267, 1318, 1680). Strict vocab shared-prefix scratch (`0b0e0a469` for `1088`), scaled integer aggregate fills (`a46d3fc75` for `1099`), MINUS anti-join counting (`f9c6607d9` for `1252`) and whole-input physical kernel sharing (`51550a8cb`) are in place. Confirm quiet Intel timing for those improvements, recover any remaining genuine >5% algorithmic regressions and unresolved Stage 5 kept-path costs (`expr-order-key` `1318`, `optional-chain` `1202`, `optional-count` `1203`, `optional-cond`/`distinct-join` `873`, `path-plus` `1201`, streamed `values-star` `1160`, Stage 5 kept-path `1074`/`1162`, Batch 20B `Vocab::decode_block_with`) before the `453` merge closes and re-baseline once post-merge. The remaining sub-5% and layout-only observations remain intact in the [item 1754 ledger](#query-costs-in-item-1754) for the Wave G post-release performance pass without pooling across hosts. | [Synthetic results](benchmarks/synthetic/RESULTS.md#pre-wave-d-quiet-intel-baseline), [X14](specs/X14-unified-executor/SPEC.md#outcome) | M |
| 693 | **The cost of the Horn rules on GO and Uberon.** GO's inverse properties take the Horn rules. On the benchmark host GO classifies in 304 ms on one thread with a peak resident set of 247.2 MiB, and on `atlas` in 300 ms against 255 ms for the EL rules alone, 17% slower, with 248 against 196 MiB. On `atlas` on one thread the Horn rules took 1.76 and 2.47 s on ore_ont_14817 and ore_ont_9663 of the ORE 2015 DL sample with the range universals left out and before the unfolded existentials left the table, measured without their disjunctive attempt, with peak resident sets of 638 and 910 MiB. They now derive 18.7 and 30.7 million conclusions on the two files against 12.5 and 8.7 million for the EL rules alone. The range of a property that chains reach is left out as a universal restriction on `owl:Thing` when the ranges of the links that end the property's paths give it, which removes 6 of 6 and 13 of 16 such universals and 5.8% and 4.5% of the time on one thread, as the [measurements](benchmarks/el-classification/RESULTS.md#classification-time-and-memory) record. The negative existential restrictions that the automata unfold leave the table of existentials, which removes 4.1% of GO's conclusions and 7.7% and 7.1% of the two files' and 0.4% to 1.1% of the instructions, as the [counts](benchmarks/el-classification/RESULTS.md#classification-time-and-memory) record. On the benchmark host on one thread the three runs take 0.5%, 1.0% and 0.8% less time than when the comparison kept unfolded existentials, below it in every round. On Horn runs that pass their memory budget, retrying with deferred automaton states cuts dynamic conjunctions by 11 to 20 times on symmetric transitive parthood (`ore_ont_9835`) and Uberon taxon disjointness (`ore_ont_11196`, `ore_ont_11553`) without touching eager Horn codegen. On `ore_ont_14817` and `ore_ont_9663`, which stay within budget, the 70,687 and 97,110 contexts of conjunctions still come from R3 extending successors by parthood automaton states and apply 66% and 69% of the conclusions. Reading the conclusions of a conjunction's largest member would save at most 1.2% and 1.0% of the conclusions, since it skips only the told subsumers and conjunctions of the subsumers the member holds, and at most 4.2% and 5.2% if the member left out the classes that no rule takes as a premise, before the cost of the messages between contexts. Such classes make 1.28 and 2.30 million of the conjunction contexts' subsumers, and the contexts apply 6.5 and 11.4 million conclusions that they do not store. The next measurement counts those repeats by the rule that sends them, on GO and the two files on one thread. | [F24](specs/F24-owl-classification/SPEC.md#the-horn-rules) | M |
| 712 | **BioTop with the disjunctive rules at three times Konclude's speed.** ore_ont_12141 of the ORE 2015 DL sample, BioTop, classifies in 31.0 ms on one thread and 14.3 ms on four on `atlas` with the reduced automata. Konclude 0.7.0 took about 23 ms on the laptop, Measure the remaining ratio on one quiet Intel host with both builds and Konclude. The subsumption check runs before a clause is built, since item 1291. The subsumption buckets keep each clause's signature and a dead hint, and a product of single premises folds in place, which together remove 3.1% of BioTop's one-thread instructions. An Intel A/B of the bucket and fold changes against their base, and Konclude on the same host, decide the item. The serialized memory admission that remains in the profile is item 1650. Sharing `owl:Thing`'s clauses with every context waits for an ontology that keeps such clauses, which no development file does without counting. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | S |
| 1650 | **Memory admission of the disjunctive rules without a lock.** A run of the disjunctive rules sets `bounds.dl`, which makes every reservation of its sink take the admission lock, update the ledger and estimate the run's memory. On BioTop on one thread, `Out::reserve`, `Run::credit` and the admission guard's drop take about a sixth of the run's cycles, and the lock itself about 3%. Admit Tier D's reservations with the atomic path that runs without `max_memory`, `charge` or `dl`, or batch them per inference, while keeping the exact peak and the refusals that the lock gives. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M |
| 950 | **The cost of the steps of a run with a bound.** On `atlas`, steps added 4.0 and 4.9% to the two ORE 2015 DL classifications that finished with counting on four threads. Time both files on the benchmark host, since the cost varies by build, and measure step overhead on ontologies that classify in under 10 ms. On eight threads on the laptop, steps made the ordinary attempts of `ore_ont_5438`, `ore_ont_13103` and `ore_ont_16680` 1.7 to 1.9 times slower, so qualify those files on item 1430's current bounded route. | [F24 step driver](specs/F24-owl-classification/SPEC.md#steps-for-a-bound-that-every-schedule-shares), [Boat profile](specs/F24-owl-classification/SPEC.md#counting-cost-on-ore_ont_6485) | M |
| 951 | **Canonical ids for rooted and eager runs in steps.** A rooted run and a run with the eager strategy that counts take one thread for their saturations under deterministic scheduling, since a rooted run interns its literals and the eager strategy its contexts in the order in which the workers meet them. Give both kinds of ids an order that no schedule changes, so that these runs share their steps among the workers, and measure what the one thread costs them until then. | [F24](specs/F24-owl-classification/SPEC.md#steps-for-a-bound-that-every-schedule-shares) | M |
| 953 | **Incremental runs with a bound on derived conclusions.** Confirm schedule-independent fallback in the module-scoped incremental DL work. Check rooted runs, unrooted counting and retry after a counting bound against fresh answers across schedules. Item 1010 checks the disjunctive boundary separately. | [F24](specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification) | L |
| 1010 | **Kept and fresh runs on the two sides of item 990's bound.** Require the incremental DL work to match fresh answers and fallback at both sides of 990 and the width limit in 1011. Retain the five-axiom, two-union case with bound 6 and counts of 4 and 2 kept versus 13 fresh. | [F24](specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification) | L |
| 1011 | **The form of item 990's bound beyond the development set.** The bound of 384 conclusions per class, at least 2,097,152, ends attempts that finish when it is off, those of `ore_ont_2738` and `ore_ont_1603` of the ORE 2015 DL final set and of disjoint copies of a generated ontology, and for files whose default bound is above the floor, the share of conclusions that the stores drop separated the attempts that finish from those that pass their memory budget within one, four and eight threads but not across them ([report](benchmarks/el-classification/RESULTS.md#the-bound-on-the-disjunctive-attempt-beyond-the-development-set)). Find and validate a stopping rule that lets such attempts finish without letting the others run on, also on disjunctive ontologies larger than the sample, Keep the held-out split for acceptance under 603 and 990 and exclude the five files shared with the EL benchmark set from this stopping-policy gate. The Phase 8 comparison records default parity and coverage separately. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 1605 | **Counting-default Intel confirmation and cost recovery** (absorbs 1415, 1606, 1608, 1665, 1666). Classify the 207 ORE 2015 DL development files on `atlas` with the counting default against runs without counting on one and four threads, and compare `ore_ont_6485`, `ore_ont_6952` and `ore_ont_10140` with Konclude 0.7.0. Verify and recover the Boat-flagged costs: `ore_ont_6485` (49–50 ms vs 12 ms without counting, exceeding the 2× bound), `ore_ont_6952`, `ore_ont_541`, `ore_ont_14817` and `ore_ont_9663` (including multi-thread fallback bounds after a failed counting attempt), the 17 development files tracked under the counting-overhead list, data attempts that count (`ore_ont_1445`, `ore_ont_3231`, `ore_ont_7584`, `ore_ont_12536`, `ore_ont_15273`), and data attempts that exceed the counting bound and fall back (`ore_ont_8273`, `ore_ont_15993`). | [F24](specs/F24-owl-classification/SPEC.md#outcome), [EL classification results](benchmarks/el-classification/RESULTS.md#counting-by-default-on-ore-2015-dl-development-files) | M |
| 1690 | **Rooted-default Intel confirmation and fallback recovery** (absorbs 1691). Recover the three confirmed rooted-default costs by sharing the EL scan and checking code layout, and confirm Boat-flagged slowdowns on ORE 2015 DL development files whose rooted attempt fails or spends heavy setup time before falling back (including `ore_ont_16462`, `ore_ont_1673`, `ore_ont_10754` and `ore_ont_15288`) via earlier refusal or cheaper normalization. Repeat the one- and four-thread ORE comparisons on `atlas` against the pre-consolidation baseline. | [Acceptance and evidence](specs/F24-owl-classification/SPEC.md#rooted-classification-on-intel), [F24](specs/F24-owl-classification/SPEC.md#outcome), [EL classification results](benchmarks/el-classification/RESULTS.md#rooted-classification-by-default) | M |
| 1225 | **The products of a one-thread disjunctive attempt.** On one thread the attempt of `ore_ont_9663` makes a product of 999 million choices and its products' steps make 355 million choices, against 1.3 million and 71 million on two threads and 22,707 and 24 million on four, and its attempt takes about 94 s against 10 to 15 s on four threads on the laptop. A single worker delivers a context's messages only at the end of its activation, which may let one context gather far more premises before its partners answer. Find the cause, and give one thread an order that keeps the products as narrow as several threads do, with the counts of every finishing attempt kept or explained. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 1621 | **Horn-with-individuals Intel confirmation (realness and subsumer reductions)** (absorbs 1025, 1720). On a Boat worker, the realness rules cut instructions by 4.5–4.7% and ran the four assertion-heavy ORE 2015 DL files (`ore_ont_4510`, `ore_ont_12901`, `ore_ont_14375` and `ore_ont_10951`) in 0.95–0.97× on one thread (with build-directory state sensitivity between arms), while `SPARKLES_HORN_RULES` levels 5–8 cut instructions by 7.6–9.3% and ran them in 0.885–0.924× on one thread and 0.911–0.963× on four (and six further affected files in 0.764–0.921× on one thread). Build both arms in the same state on `atlas` and run two separate one- and four-thread Intel checks with matched taxonomies: (1) compare base and levels 2 and 4 on the four assertion-heavy files beside controls `ore_ont_9855`, `ore_ont_4755`, `ore_ont_16444` and `ore_ont_5566`, and (2) compare base and levels 4 to 8 on the four assertion-heavy files beside `ore_ont_10621`, `ore_ont_9855`, `go.ofn`, `chebi_lite.ofn` and the unchanged control files (retaining unchanged-input parity against item 1028). | [F24](specs/F24-owl-classification/SPEC.md#outcome), [EL classification results](benchmarks/el-classification/RESULTS.md#horn-individuals) | S |
| 1744 | **The cost of the meter on the DL clause store's insertion scans.** The forward and backward subsumption searches of an insertion count each entry they read on a meter through a callback, so that a long scan answers a stop. On `forge`, the first build of `3985bc189` without the charge for these reads classifies `ore_ont_5303` of the ORE 2015 DL set in 1.42 times the time of `166174038`, whose store scanned without a meter, on one thread, 1,090 ms against 766 ms with equal work, and in 1.09 times on four threads, slower in each of five interleaved rounds. `ore_ont_1853` takes 1.12 times on one and four threads, which the measurement does not attribute to a stage. Count a posting's entries in spans as `Meter::span` does, or keep the count in the scan and pass it to the meter in batches, so that the checks keep their cadence, and time both files by stage. A forward search that is generic over its callback is [recorded as not kept](PERFORMANCE-EXPERIMENTS.md#reasoning). | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S |
| 1028 | **F24 Intel EL and Horn layout and timing ledger** (absorbs 819, 890, 968, 991, 1012, 1027, 1090, 1224, 1234, 1695). Consolidates the quiet Intel EL and Horn timing and code-layout checks across `ore_ont_13482` (one-thread `.text.sparkles_sat` DSB conflict and four-thread drift across matched `MBX_LEARNED_INCREMENTAL=false` builds), `ore_ont_9855` one thread, `ore_ont_10140`, `ore_ont_6952`, `ore_ont_11460`, GO, `ore_ont_10951`, ChEBI lite, `ore_ont_1370`, `ore_ont_16744`, `ore_ont_10073`, `ore_ont_3836`, disjunctive-attempt time outside final Horn saturation on `ore_ont_9663`, `ore_ont_14817` and `ore_ont_8737`, and warm runs of small ORE 2015 DL files. Time each cohort on matched `MBX_LEARNED_INCREMENTAL=false` builds on one quiet Intel host without pooling across hosts, attribute code-layout versus algorithm work by stage, and recover confirmed regressions in the Wave G post-release performance pass. See the [item 1028 ledger](#classification-costs-in-item-1028). | [F24](specs/F24-owl-classification/SPEC.md#outcome), [EL classification results](benchmarks/el-classification/RESULTS.md#classification-time-and-memory) | M |
| 954 | **The comparison of a kept classification.** A classification that keeps its contexts normalizes every axiom, builds its index, compares it with the last one and invalidates on one thread. On the Gene Ontology with one thread the build takes about 80% of a kept Horn run's index stage, as in a full run, the table and index comparison with the measurement of the new index 17 to 24 ms, the invalidation's scan of 77,754 contexts 13 to 16 ms and its last pass 8 to 32 ms. Compare, scan and drop the links of cleared contexts in parallel and time it on an Intel host, and once an edit's closure reaches most contexts, clear every context in place, since starting again builds the index a second time. Measure both on the benchmark host. The sort of one expression's disjointness-set numbers runs between two asks of the deadline, so make it interruptible if a class in many disjointness axioms stretches that time. | [F24](specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification) | M |
| 955 | **The steps a kept classification repeats.** A kept OWL 2 EL run patches its normalized axioms, index and taxonomy, and keeps and patches the coverage of a run that leaves axioms out. On `atlas` against ELK 0.6.0, warm end-to-end kept edits trail ELK by 1.86–8.07× on `--no-coverage` GO and ChEBI lite later removals and 1.53–6.57× on the twelve large ORE restores. On GO with one thread the kept index step still takes about 14 ms and the taxonomy step about 8 ms, against 0.3 ms of saturation. An edit that only removes axioms, or only adds axioms whose triggers are neither in the base nor clean, keeps every clean class and extends only the affected dirty ones again, so 37 of 48 EL-only GO edits keep the clean classes. The 6 additions whose triggers are clean and that reach more than a quarter of the entities still extend every class again, at about the cost of the cold pass, and the narrowed passes still walk the whole affected closure and take 100 to 140 ms on many edits, so bound the cold extension that a clean addition adds and extend fewer dirty classes again. The uncapped closure of those edits was measured only on GO, and one that passes the work budget now runs the cold pass where the cap used to extend every class on the retained index, so measure ChEBI lite and the ORE EL files as well. The retained taxonomy is captured on the first edit rather than by the cold run, so the first edit builds the taxonomy in full. Kept Horn runs, which classify GO without `--el-only`, normalize every axiom and build their index and taxonomy again, and disjunctive runs recompute their candidates. A cold run with immediate coverage, the library's default, now builds the retained coverage, about the cold pass's steps, and keeps it, which raised the classifier's GO estimate from 122 to 209 MB, so measure the cold coverage time on `atlas` against the base, and measure single-axiom edits against ELK on GO, ChEBI lite and ORE. The part of the coverage bound for the base passes grows with each added axiom and a removal takes nothing out of it, so credit removals as the class shares are credited. | [F24](specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification), [ELK incremental results](benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk) | L |
| 895 | **Number restrictions by search.** Counting is on by default since item 896, and the three `dl-q` files of the ORE 2015 DL sample classify with counting, but in the one-thread rounds on a Boat worker `ore_ont_6485` took about four times its run without counting (item 1605). Before items 894 to 896 the counting run finished on none of the three. On the two versions of the Protein Ontology the contexts that spent its bound held equality clauses that a few dozen to a few hundred partitions of the successor terms satisfy, 18 and 108 for `PR_000024883` and 720 perfect matchings for `PR_000026735`, and a census of the told axioms finds up to 331,776 mappings for `PR_000027411` and `PR_000027412`. On ore_ont_6485 the cost was the case analysis of a union filler and the combinations of predecessor markers in two hypothetical successors shared by 21 and 4 predecessors. Design the counting part as a search over branches, inside the contexts or through a tableau, with its soundness and completeness argument reviewed before any code, starting from the counts and the options that [F24's exploration round](specs/F24-owl-classification/SPEC.md#item-894s-exploration-round) ranks, and end the item when the three files classify with counting on within the speed target and no development file costs more than twice its run without counting. | [F24](specs/F24-owl-classification/SPEC.md#item-894s-exploration-round) | XL |
| 729 | **Counting fixtures past the bound.** `shiq-028` of the generated counting fixtures passes a bound of 8 million derived conclusions with the order between number restrictions and without it, and `shiq-038` finishes in 821,347, past the default bound. [F24](specs/F24-owl-classification/SPEC.md#compound-qualifiers-of-number-restrictions) records the trace of `shiq-038` and of two generated ontologies, whose work is in the at-most rule, in paramodulation and in the clauses derived again for a successor term, on every schedule. Find which inference makes the clauses and cut it, for example with the certificates of 731, or show that they need the simplification of the paper's Section 5.2 in full. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M |
| 730 | **The reflexive closure of a transitive role in the EL tier (`ore_ont_3215` budget)** (absorbs 713). `∃R.D ⊔ D` over a transitive R is `∃R'.D` for the reflexive closure R' of R, the form of the 36,646 definitions of `ore_ont_3215` that previously exceeded the disjunctive rules' budget. Take reflexive roles in the EL tier and rewrite a union of an existential restriction and its filler into it, so that the definitions need no case analysis. Reflexive roles also need the `S(x, x)` literals and equality with the predecessor in Tier D, which it still leaves out. Compare the taxonomy against Konclude 0.7.0. Check the derived-work cap and the sound Horn fallback that runs in 4.4–4.6 s on four Atlas threads and reports 18,323 axioms. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M |
| 731 | **Certificates for the predecessor in Tier D.** A certificate that two successor terms differ cuts the equality between them, but the equalities of a successor with the predecessor `y` are not cut, since they are neither indexed nor simplified, and the clauses that carry them become partners of Eq and Factor. Index the equalities of successors with `y`, cut a complementary equality and inequality in both directions, and index the certificates of `y` by their class so that a certificate for a successor atom inspects only the classes disjoint with it. Keep the guards, and keep simplification apart from the premises of the rules. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | M |
| 732 | **The smallest disjunctive files after counting.** Against the build before counting, interleaved runs on the laptop show five disjunctive-tier files that take 4 to 10 ms 12 to 39% slower, 1 to 2 ms each, while the 20 that take 30 ms or more are 14% faster by geometric mean. Against the current main, GO and ChEBI lite on the benchmark host are within 1.3% on one and eight threads over three interleaved rounds, except ChEBI lite on eight threads at 0.92 with the rounds ranging 382 to 459 ms. A run with counting off differs from main in the EL path by one test in the saturation's check, so the cause of any remaining slowdown is the layout of the disjunctive worker or the clause store. Measure the small files on the benchmark host with the bench units, count instructions, and look at the inlining of the disjunctive worker's activation. | [F24](specs/F24-owl-classification/SPEC.md#the-disjunctive-rules) | S |
| 668 | **The reverse mapping on several threads.** A classification of a file of triples spends most of its time in the reverse mapping of the OWL 2 mapping, which runs on one thread. On `atlas` it takes 1.4 s of GO's 2.9 s and 2.9 s of ChEBI lite's 5.7 s from RDF/XML, after the parse on several threads, and the store path pays it too. Group the triples' structures by subject in parallel, read independent axioms on several threads and merge their axioms in the order one thread gives. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 669 | **RDF/XML loads on several threads.** The loader parses RDF/XML on one thread. The file path of `sparkles ontology classify` cuts a document between the top-level elements of `rdf:RDF` and parses the pieces on several threads with the sequential parse's triples and errors. Give `sparkles load` and the other loaders the same cut, with each piece's blank node scope kept apart as the whole document keeps it. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S–M |
| 670 | **More functional-style documents without a store.** A functional-style document goes through a store in memory when the reverse mapping of its triples could read it otherwise, such as one with an anonymous individual, an undeclared entity, an `ObjectInverseOf` outside a plain property assertion, an n-ary equivalence with an expression, or an axiom that an annotated copy shares a triple with. Each such document pays for the store, about three times the file path on ChEBI lite. Read these documents into the axioms that the mapping's round trip gives, with the store's labels and typing, so that they keep the file path. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 647 | **Integer class ids through the EL classifier.** Normalization hashes each IRI once and holds it once, and a class's expression is found by its id. The taxonomy still sorts the classes by comparing IRIs and finds a class's node by a binary search on IRIs. Give the classifier the ontology's term ids, or intern IRIs once into integers shared with the ontology, so that only the output names a class by its IRI. That would take most of the IRI comparisons out of the taxonomy, which takes 267 ms of `ore_ont_868`'s 599 ms on eight threads on forge. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 648 | **EL contexts with less overhead.** `ore_ont_13482` gives 659,619 contexts with 23 conclusions each. Small contexts keep their subsumers in lists, and marking a context active touches no shared counter, but each activation still pays a context allocation and a slot lookup. Its saturation takes 544 ms on one thread on forge. Allocate context state from per-worker slabs and take fewer locks per activation. A saturation 40% faster would take that ontology from 0.90 to about 0.68 s on one thread. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 683 | **EL saturation order on ChEBI lite.** ChEBI lite's axioms in the order of its RDF/XML file, which the reader sorts, saturate about 40% slower on eight threads than in the order of its functional-style file, with the same conclusions. Find which order of roots keeps hub contexts from becoming long activations, and order the roots so that every input saturates as fast as the best order. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S–M |
| 684 | **The EL index stage on several threads.** After the parallel normalization, the index stage takes 263 ms of `ore_ont_868`'s 599 ms on eight threads on forge, mostly the merge of the chunks' names and expressions and `Index::build`, which run on one thread. A merge through sharded tables measured slower, as [PERFORMANCE-EXPERIMENTS.md](PERFORMANCE-EXPERIMENTS.md) records. Build the index's records in parallel chunks and find a merge that scales. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 600 | **Mixed-load writes on forge with load-based placement.** The forge mixed-load rows of the writes benchmark were measured while every request ran on the performance cores. Run the 1.05M and 10.5M mixed loads on `forge` again with the placement of item 583 and update the writes results and the BENCHMARKS row. | [X06](specs/X06-benchmark-coverage.md#request-placement-under-concurrent-load) | S |
| 601 | **Two commit speeds under mixed load.** With 16 readers on `atlas`, a durable single-triple commit took either about 2.4 ms or 3.2 to 3.9 ms, in runs of each, under every request placement. Find whether the drive's state, the WAL's sync or the group-commit fence sets the slower speed, and remove it if the engine causes it, since it widens the write rows' run-to-run spread. | [X06](specs/X06-benchmark-coverage.md#request-placement-under-concurrent-load) | S–M |
| 510 | **Streaming alternative closures with two unbound ends.** A path such as `?s (ex:p\|ex:q)* ?t` still reads its whole edge relation before the first row, so an `ASK` of it on DBpedia fails the 2 GiB budget where the simple-predicate form answers in under a second. Walk such an alternative by index lookups from chunked start nodes under a `LIMIT` or `ASK`, and measure whether the full closure should keep the edge relation. | [X08](specs/X08-disk-spill-and-server-memory.md#property-path-closures-2026-10-31), [Querying](querying/README.md#planning-and-execution) | S |
| 511 | **Edge relation cost of an alternative closure with two unbound ends.** `?a (ex:advisor\|ex:worksFor)+ ?b` at 100,000 people measured 2.8% slower on Namespace after its edge relation was charged as it is built, at 79.2 ms against 77.1 ms with every round between 1.02 and 1.03. Confirm on an Intel host or forge and, if it holds, build the charged adjacency lists without the per-graph lookup for each edge. | [X08](specs/X08-disk-spill-and-server-memory.md#property-path-closures-2026-10-31) | S |
| 519 | **Charged predicate counts in the reasoner.** The reasoner's base caches the stored count of each predicate it probes for the whole run without a charge to the memory budget, and the closure operators charge their share only while they hold it, so a run that starts again without operators leaves those entries uncharged. Charge the cache where it grows. | [F23](specs/F23-reasoner-core/SPEC.md#closure-operators) | S |
| 522 | **OWL2Bench at 10 universities.** With closure operators, OWL 2 RL materialization of OWL2Bench completes at 5 universities in 44 s at 9.5 GiB, but at 10 universities it exceeded a 28 GiB limit. The profile of item 835 found the peak of the 5-university run in the operators' first step, which held 52 million outputs and the merge's buffers for all of them at once while the derived tier held 2.1 GB, and item 865 merges an operator's pairs in batches. Profile the 10-university run with that step bounded, and bring it within the memory of a 32 GiB host. | [results](benchmarks/reasoning/RESULTS.md#owl2bench) | M |
| 523 | **Entailment analysis with the full OWL 2 RL rule set.** The rules added to `owl-rl` raise its rule count from 108 to 152, and each oracle run of a justification evaluates all of them, so the class-support justification test with about 3,000 checks went from 5.9 to 7.5 s in a development build. Evaluate only the rules relevant to the analysed target in each oracle run, or reuse one run's closure across the checks that share it. | [F23](specs/F23-reasoner-core/SPEC.md#owl-2-rl-rules) | S–M |
| 1222 | **Demand closures for the values asked alone.** A query-time closure operator emits the pairs of every value its copy's magic facts hold, and the magic rules of a transitive copy ask for every value the chain reaches, so a chain of n values asked from its first derives about n²/2 pairs where n would answer it, as the joins do. Give the operator its own edge key so that it emits only the pairs of the query's own seeds, and measure OWL2Bench q2, q7, q12 and q19 and the reasoning latency gate against the current operators. | [F23](specs/F23-reasoner-core/PLAN.md#phase-2-closure-operators-in-demand-programs-item-521s-first-half) | M |
| 1226 | **Closed relations across the runs of a demand session.** Within one run, a closure operator skips a relation that a copy binding neither end closed, until an edge that is not a merged pair arrives. A later staged run of the session still scans the closed relation once, with a copy that binds neither end, which at OWL2Bench(1) q12 reads 1.3 million edges and merges nothing. Keep the closed rows and merged pairs across the session's runs, clear them on a restart without operators, and measure q2, q7, q12 and q19 and the reasoning latency gate. | [F23](specs/F23-reasoner-core/PLAN.md#phase-2-closure-operators-in-demand-programs-item-521s-first-half) | S |
| 1244 | **Small costs of the closure operators in demand programs.** It holds one line per accepted small cost. On `forge`, `owl-rl` uncached demand `q6` of `5ef06e3f` was 2.5 to 3.6% slower than `5f3f69c2` in 29 of 30 rounds at about 1.6 s. On `forge`, `owl-rl` uncached demand `q5` of `5ef06e3f` was 4 to 8% slower than `5f3f69c2` in 27 of 30 rounds at about 35 ms. Count instructions for both queries, and if the sort of a session's exported facts causes the cost, sort only the tables that are cached or reused, by the next F23 Phase 2 change or Wave D reasoning integration (2026-12-31), whichever comes first. | [F23](specs/F23-reasoner-core/PLAN.md#phase-2-closure-operators-in-demand-programs-item-521s-first-half), [measurements](benchmarks/reasoning/RESULTS.md#query-time-closure-operators-on-owl2bench) | S |
| 445 | **First-call cost of a Python file-object load.** A one-triple load from a file object in a new process measured 6.4 ms on atlas, against 2.7 ms for the previous binding's transaction. Find where the 4 ms go, such as the start of the signal watcher and of the request's thread, and remove the fixed cost. | [Loading results](benchmarks/loading/RESULTS.md#python-file-objects) | S |
| 1 | **Benchmark refresh (v1 core cells in `E1`/`F8`, remainder in Wave G).** Qualify the 6 core benchmark cells (Cells 1, 2, 4, 5, 6 and 12) on the post-`453` executor and regenerate the published v1 tables across `E1`, `E2`, `E8`, `E9` and `F8`. Remaining X06 batches, Cells 3, 7–11 and 13–16 and extra comparator reruns follow in Wave G. | [X06](specs/X06-benchmark-coverage.md), [F16](specs/F16-materialization-at-scale.md), [X08](specs/X08-disk-spill-and-server-memory.md#33-the-default-and-small-profiles) §3.3 | M |
| 452 | **Benchmark coverage (6 core cells + Demos 2.1 & 2.4 in Waves E–F, remainder in Wave G).** Use the delivered X06/X14 gates to qualify Cells 1, 2, 4, 5, 6 and 12 and Demos 2.1 and 2.4 for v1. Cells 3, 7–11 and 13–16 and Demos 2.2, 2.3, 2.5, 2.6 and 2.7 follow in Wave G. | [X06](specs/X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream) | XL |
| 791 | **An OWL 2 RL reference engine.** Konclude, HermiT and ELK do not materialize OWL 2 RL. Nemo, an open-source Rust Datalog engine, is the reference, with the OWL 2 RL/RDF rules written as a Nemo program, and its closures equal Sparkles' triple for triple on LUBM, OWL2Bench and the W3C OWL 2 RL test cases. `mise run bench:rl-reference` times full materialization on one and all threads, incremental insertion and deletion and peak memory. [Full materialization times and memory](benchmarks/reasoning/RESULTS.md#against-nemo) on a benchmark worker are published for LUBM(10), LUBM(100) and OWL2Bench(1) and (5) under the `owl-rl` and `rdfs` profiles, and Sparkles is ahead of Nemo on every row. The remaining work runs the same measurement on the benchmark host, adds OWL2Bench(2) to (4) and the incremental runs, and records each loss as its own item. | [X06](specs/X06-benchmark-coverage.md#owl-2-rl-reference-engine), [Reasoning methodology](benchmarks/reasoning/README.md#the-owl-2-rl-reference) | S |
| 872 | **Incremental insertion at OWL2Bench 5.** An insertion of the benchmark's change at five universities takes 619 s against 84 s at four, about seven times as long for 1.7 times the data, close to Nemo's full run of 757 s and twelve times Sparkles' own full run on 20 threads, with the closure equal to Nemo's. Profile the insertion at scales 4 and 5 and find the step whose cost grows faster than the data. | [Reasoning](reasoning/README.md#reasoning-and-validation) | M |
| 792 | **OWL 2 DL consistency and realization against Konclude.** The DL comparisons measure classification only. Add the consistency and realization tasks of the ORE 2015 DL sample against Konclude and HermiT, with the same answer check and timing as classification, now that item 692 takes Horn ontologies with individuals and once phases 6 and 7 of item 603 take the others. Konclude 0.7.0-1138 writes only `owl:Thing` for 1,817 individuals of `ore_ont_10929` that have an asserted class, and the converter of `konclude.py` rejects an input with anonymous individuals, so the comparison needs a rule for both. | [X06](specs/X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream), [F24](specs/F24-owl-classification/SPEC.md#outcome) | M |
| 794 | **OWL 2 QL query answering against Ontop.** Compare Sparkles' OWL 2 QL rewriting answers and query times with Ontop's rewriting on the NPD benchmark and on LUBM's QL fragment, and record each loss as its own item. | [X06](specs/X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream), [F17](specs/F17-query-time-reasoning.md#outcome) | M |
| 795 | **Query-time OWL 2 RL reasoning against a backward-chaining engine.** RDFox and Nemo materialize and do not reason at query time. After item 190 fixes the per-query cost, compare on-demand OWL 2 RL answers and latency on LUBM with GraphDB or Stardog, whichever license allows publishing the numbers. | [X06](specs/X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream), [F17](specs/F17-query-time-reasoning.md#outcome) | M |
| 796 | **Justification cost against the OWL API explanation tools.** Item 18's minimal justifications have no outside comparison. Compare the justifications found and the time per entailment with the OWL API's explanation module over HermiT on GO, ChEBI lite and a sample of ORE 2015 entailments, after F24's justifications are available for classification. | [X06](specs/X06-benchmark-coverage.md#benchmark-gates-and-competitive-coverage-workstream), [F24](specs/F24-owl-classification/SPEC.md#outcome) | S |
| 533 | **Equality-stage fixtures in the reasoning latency gate.** Add the soundness fixture, the selective OWL RL views with and without `owl:sameAs`, the schema-heavy view and the tiny feedback view of item 190's local measurements to `bench:reasoning-latency`, so that the equality table and rule index have a gate on forge. | [F17](specs/F17-query-time-reasoning.md#local-measurements-of-the-equality-table-and-rule-index) | S |
| 534 | **Streamed response cost (v1 core in `D10`, tail in Wave G).** Recover genuine >5% sub-0.3 ms streaming overhead alongside [item 1754's ledger](#query-costs-in-item-1754) and reconcile the harness store arrangement before the `453` merge (`D10`). Complete valid multi-thread and eager confirmation preserving the host and both revisions, plus historical pre-merge commit bisects, follow in Wave G. | [X14 plan](specs/X14-unified-executor/PLAN.md#the-hand-off-of-a-streamed-response-item-534), [X14 outcome](specs/X14-unified-executor/SPEC.md#the-streamed-response-cost), [Synthetic results](benchmarks/synthetic/RESULTS.md#pre-wave-d-quiet-intel-baseline) | M |
| 572 | **First query after an idle start.** A first query that arrives a while after readiness is slower, as X07 records for `path-plus` at 10.5M. At 1.05M the added time of cold `count-all` is in its one vocabulary read, consistent with the NVMe drive waking. Find where the 10.5M time goes, and decide whether plan-time lookups such as `rdf:type` should be resolved at open, which X07's rule against reads before readiness must allow. | [X07](specs/X07-cold-sparse-reads.md#first-request-after-a-start) | S |
| 573 | **Dense export reads at 1.01B.** Cold `export-1m` on the 1.01B store in format 3 takes 1,293 ms, 4% above the 1,239 ms that X07 §9 took from a format 2 store, and 22,118 ms with `SPARKLES_IO_HINTS=off`, where on format 2 the export without hints took 1,231 to 1,239 ms and was the faster of the two. Find whether the export reads more pages in format 3 and why the reads without hints are 17 times slower, before item 513 makes the switch test-only. | [X07](specs/X07-cold-sparse-reads.md#dense-reads-at-101b) | S |
| 574 | **Warm `regex-iri` and `lang-filter` in the build with the startup warm-up.** On forge at 10.5M the build that added the warm-up and the code mapping runs warm `regex-iri` 8.1% and `lang-filter` 5.3% slower than main in each of eight rounds, and the same binary with both steps turned off runs them as fast as with them on. Count instructions and cycles per request to tell added work from code placement, and fix the placement if it is placement. | [X07](specs/X07-cold-sparse-reads.md#first-request-after-a-start) | S |
| 1273 | **Planning sample of a single-pattern group.** Cold `contains` at 1.05M spends 3.9 to 6.4 ms of its 11 to 14 ms in the server on planning, where `sample::prepare` decodes four PSO columns to estimate a filter's selectivity for a group of one pattern. Skip the sample for such a group, or take it from the permutation the scan reads, and check that plans with an outer join, a UNION or a subquery over the group do not change. Sparkles already leads Fluree on cold `contains`, so this is headroom, not a loss. | [X07](specs/X07-cold-sparse-reads.md#remaining-cold-gaps) | S |
| 1274 | **Warm `contains` after an idle gap.** On `forge`, a warm `contains` that reads no index block takes about 6 ms instead of 2 ms after the server sits idle for 1 to 2 s, and the cause is not known. The cold-scan run record keeps the measurement in `idle-warm-server.txt`. Find the cause, whether in the drive, the CPU or the server, and remove it where it is the server's. | [X07](specs/X07-cold-sparse-reads.md#remaining-cold-gaps) | S |
| 516 | **Cold check of the join lookahead on warm lookups.** The index join asks the block cache whether the segments of a fresh block's first range are held before it reads them, and warm `star-lookup` and `employee-docs` run 1.6% and 2.5% more instructions per request for it. Decide on the walk at the cache miss instead. | [X07](specs/X07-cold-sparse-reads.md#phase-4-and-the-join-read) | S |
| 33 | **Per-call overhead in the bindings.** On atlas at 105,302 triples, `Graph.contains` in the JVM takes about twice the time of Jena's in-memory store, a Python value lookup about 1.4 times pyoxigraph and Node `has()` about 6.5 times N3.js, and a probe of the batched calls still takes 1.7 times Jena's store and 3.7 times N3.js. The steps left are a build of the Python extension without PyO3's reference pool, which needs the extension's drops of Python references outside the GIL wrapped first, one memory reservation per cursor row instead of one per cell, and the thread hand-off of a small Node query, which takes about 47 µs against a 30 µs target. Item 946 takes the sorted batch probe, and the published tables need a refresh from the benchmark host. | [P01](specs/P01-python-bindings.md#per-call-costs-after-the-second-pass), [P04](specs/P04-jvm-bindings/OUTCOME.md#roadmap-follow-ups-2026-10-12), [P05](specs/P05-node-bindings.md#roadmap-follow-ups-2026-10-12) | M |
| 946 | **A sorted batch probe in the index.** The batched probes `Dataset::contains_all`, `containsAll`, `hasAll` and `contains_all` look each quad up on its own, and the block cache lookup of each quad takes about a fifth of a batch of 64. Sort a batch's id quads into the index's order and probe them in one pass that reads each block once, over the base index and the delta, with the answers returned in the caller's order. Keep the single probe for a short batch where the sort measures slower. | [P04](specs/P04-jvm-bindings/OUTCOME.md#roadmap-follow-ups-2026-10-12), [P05](specs/P05-node-bindings.md#roadmap-follow-ups-2026-10-12) | S |
| 40 | **Memory footprint (Intel RSS confirmation).** RSS probes now separate anonymous, file-backed and shared pages after the same idle interval and the memory guide fixes scale targets (`E1` Part 1). Confirm matched RSS comparisons for idle server, Python process and full-text index builds on a quiet Intel host. | [X08](specs/X08-disk-spill-and-server-memory.md) Phase 3 | S |
| 84 | **Large query plans.** Wide pure subject stars now plan as balanced joins without the pair queue (`018c979ae`). General n-ary joins to lift the 4,000-level plan limit and non-star quadratic planning remain open. | [X05](specs/X05-streaming-query-execution.md#large-basic-graph-patterns) | M |
| 88 | **Allocator overhead of the server-wide caches (Intel confirmation).** Result cache weights, namespace usage, entry ceilings and retained leases are aligned and redundant shared column allocations are removed (`E1` Part 1). Confirm matched allocator overhead and microquery instruction comparisons on a quiet Intel host. | [X08](specs/X08-disk-spill-and-server-memory.md#gates) | S |
| 91 | **Large SP²Bench answers (10M quiet-host profile).** Pending wire decodes and the HTTP streaming prefix are bounded under independent query and result limits (`E1` Part 1). Run a full 10M `q4` profile with the raised 4 GiB response limit on a quiet host. The `q12b` comparison is inside the ten-percent tie band. | [X06](specs/X06-benchmark-coverage.md#matched-query-comparisons), [follow-up](specs/X06-benchmark-coverage.md#sp2bench-q4-and-q6-follow-up-2026-10-23) | S |
| 496 | **Order restoration of spilled joins.** A spilled hash join below an operator that relies on its probe input's order, such as an ORDER BY, a DISTINCT, a LIMIT or a grouping with GROUP_CONCAT or SAMPLE, numbers its probe rows and writes its output once more to merge it back into that order. Restore the order with fewer writes, or let a sort above the join order its ties without it. | [X08](specs/X08-disk-spill-and-server-memory.md#spill-execution-costs-and-the-default-item-93-2026-10-31) | S–M |
| 497 | **DISTINCT over value-ordered input.** A DISTINCT above an ORDER BY that cannot move below the sort, or above a ranking or a join that passes such an order on, keeps the set of every row it emitted and fails at its budget. Hold one run of equal sort keys at a time when every sort key is projected, as a DISTINCT over input ordered on a column does, because an unprojected key can put equal rows in different runs. | [X08](specs/X08-disk-spill-and-server-memory.md#spill-execution-costs-and-the-default-item-93-2026-10-31) | S |
| 1345 | **Write latency during online full-text configuration.** At 10.5M triples, measure median single-triple write latency during first enablement and reconfiguration. Compare each build to the idle baseline and to writes with group commit disabled, since writes use the solo path during configuration. | [F03](specs/F03-full-text-search/OUTCOME.md#roadmap-follow-ups-2026-10-12) | S |
| 448 | **Small costs that the indexed group-commit gates accept.** A writer that finds a healthy idle coordinator skips speculative admission and predecessor checks under the writer lock. Intel writes verification remains for serial spatial inserts and deletes at 10.5M and spatial readers under mixed load at 1.05M. | [X09 Outcome](specs/X09-group-commit-by-default.md#phase-4) | S |
| 696 | **Code alignment of the join loops.** The build that made the regular-expression map and the value cache's shards lazy ran `distinct-join` at 1.037 of the build before it on atlas with 12 threads, 3.66 against 3.54 ms, and at 1.036 of the stage 4 build on forge. All of the time is in the hash join's probe loop, now `join::hash::Join::pairs`, whose code is the same size in both builds and starts 32 bytes later within its 64-byte line. The same build ran `star-lookup` with one thread on forge at 1.031 of the build before it and 1.019 of 005df56d, 1.1 µs more with an upper bound of 1.026, and all of that time is in the binary search of the galloping reads, now `join::gallop::search`, whose code is the same and starts 16 bytes into its line instead of at its start. Streamed `star-lookup` read 1.017 of main before item 679 and was not measured again. Measure how much of these loops' time depends on their alignment, for example with loop alignment flags or by moving the loops, and make their speed independent of where the linker places them. | [X14 Outcome](specs/X14-unified-executor/SPEC.md#per-query-costs-after-stage-4) | S |
| 160 | **FSST single-term lookups.** Looking up one term at a time with FSST costs more than decoding each earlier key in full, which slows `star-join` and cold long-literal lookups. A lookup that plans every key's need from the last key back measured 7% slower on single lookups, because the lookups wait on memory more than on decoding. Profile the cold lookups and find a path that keeps the partial decode for long literals without the cost on short keys. | [X11](specs/X11-index-compression-and-predicate-patterns.md#item-108-faster-fsst-reads) | S |
| 170 | **Reader tail of the parallel full-text checkpoint.** Since a checkpoint synchronizes its files from eight threads, the mixed full-text reader p99 at 1.05M measured about 4% higher, within the spread of the runs. Measure it with more rounds, and if the checkpoint's share holds, try fewer threads or a lower I/O priority for the synchronizing threads. | [X09 Outcome](specs/X09-group-commit-by-default.md#phase-4) | S |
| 276 | **Unweighted path searches after item 150.** Forge measured the unweighted `ps-pair`, `ps-pair-all`, `ps-pair-k5` and `ps-values10` 3 to 4% slower in every round and weighted `path:allShortest` 2.3% slower, although item 150 does not touch their searches. The Namespace screen of item 277 then measured `ps-pair-all` 1.9% and the weighted cheapest pair 0.5% slower, which it judged to be noise. Compare their code generation in both builds and profile them to find what changed, and recheck the item 277 pair on forge. | [Benchmarks](benchmarks/graph/RESULTS.md#weighted-pair-searches) | S |
| 225 | **The F13 benchmarks.** The SNB update streams with live short reads and views, BSBM's mix with views and the fan-out test of 1,000 subscribers are not built. A grouped COUNT's pass is only 15 to 35 times cheaper than the query on synthetic data, short of the 100 times target. | [F13](specs/F13-incremental-views-and-provenance.md#outcome) | M |
| 226 | **F13 write-screen and view-pass cost verification** (absorbs 265, 506, 529, 907, 963). Change-ring attach/detach behavior across views, live queries and internal circuits is verified by regression test. Run one matched quiet Intel or qualified write-screen verification across view-free and view-attached commits: measure and reduce the commit-path change-ring copy cost while consumers are attached (~4% on two-quad `atlas` commits), isolate persistent WAL and vocabulary commit variance before assigning view costs, verify whether historical internal-circuit (`two-hop-count`, `writers`), provenance-annotation (`team-sizes`, `types-grouped`) and multi-view write-screen (`serial-literal`, `mixed`) deltas hold on current `main`, and check `path_pass_against_recompute` single-size pass timings (`reach-one`, `people-under`). | [F13](specs/F13-incremental-views-and-provenance.md#outcome) | S–M |
| 528 | **Witnesses through recompute nodes, correlated EXISTS and template blank nodes.** Rows of a `recompute` node, rows a correlated `EXISTS` keeps and triples of a CONSTRUCT template with blank nodes carry provenance with unknown atoms, so they report `truncated` with no witnesses. Evaluating such a subtree with annotations, or splitting a solution's derivations across its occurrences, would give them witnesses. A correlated `EXISTS` could keep its input rows' annotations and add the condition as an unknown factor. | [F13](specs/F13-incremental-views-and-provenance.md#provenance-annotations) | M |
| 904 | **The remaining EXISTS positions in views.** An `EXISTS` in a `BIND`, in an `OPTIONAL` filter or in an aggregate's argument, and a correlated `EXISTS` under `GRAPH`, are `recompute` nodes. Evaluate them per row as the `ExistsFilter` operator does, with the enclosing graph wrapped around the condition's pattern. | [F13](specs/F13-incremental-views-and-provenance.md#aggregates-and-correlated-exists) | S–M |
| 905 | **One GROUP_CONCAT order and one choice among tied values.** A view joins a group's values in their `ORDER BY` order and a one-off query in the order its rows arrive, so the two strings can differ in the order of their parts. Among values that `ORDER BY` does not tell apart, such as `"01"^^xsd:integer` and `"1"^^xsd:integer`, a view's `MIN` and `MAX` report the value that entered the group first and a one-off query the first in its row order, which a compaction can change. Decide one order and one choice for both, which item 826's accumulator trait can carry, and measure the cost on the eager path. | [F13](specs/F13-incremental-views-and-provenance.md#aggregates-and-correlated-exists) | S |
| 906 | **Scoping a correlated EXISTS through its joins.** The `ExistsFilter` operator finds the rows a change touches by scanning its rows against the bindings the changed quads give, and a pattern of the condition without an outer variable sends every row to the engine again. Index the rows by their correlated bindings when a view holds many, and follow a changed quad through the condition's joins to the outer variables it reaches, so an age inserted for one person touches the rows of the people who know that person rather than every row. Measure on the `knows-older` view first. | [F13](specs/F13-incremental-views-and-provenance.md#aggregates-and-correlated-exists) | M |
| 530 | **Estimate-ordered probes in plain passes.** A plain pass extends a changed quad by the pattern with most bound positions, so a new member of a large team in `colleagues-known` can scan the whole team. The annotated path reads the pattern with the fewest estimated quads and passes 9 times faster on that view. Use the same order for plain passes, and measure it on forge. | [Writes benchmark](benchmarks/writes/RESULTS.md#provenance-annotations) | S |
| 531 | **Faster annotated builds.** An annotated build matches its patterns with nested index probes, because the query engine does not report the quads behind a row. A three-pattern join over 200,000 people takes 2.2 seconds against 9 ms without annotations. Join the patterns with hash or merge joins that keep each row's quads. | [F13](specs/F13-incremental-views-and-provenance.md#provenance-annotations) | M |
| 554 | **Witness option check on an Intel host.** With witnesses off, a Namespace host measured OWL 2 RL materialization of OWL2Bench with one university 7% slower in median and LUBM with 10 universities 5% slower than the build before item 416, though means were within 3% and the path only checks an option. The latency gate on the same host flagged five queries under 0.6 ms, `owl-rl` materialized `q4`, `q5` and `q12`, `rdfs` on read `q13` and `rdfs` demand-cached `q7`. Repeat both A/Bs pinned on forge and find the cause if a difference holds. | [results](benchmarks/reasoning/RESULTS.md#reasoner-witnesses) | S |
| 556 | **Stored reasoner derivation records (Wave G).** Item 836 (`D6`) delivers compact in-memory columnar derivation records in the F23 derived tier (superseding pre-F23 antichain witness speed optimization). This item retains persisting those columnar records with the stored closure in a versioned format after item 9 Phase 2's derived layer lands. | [F18](specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416), [F23](specs/F23-reasoner-core/PLAN.md#phase-3-derivation-records-and-compact-provenance-item-836) | M |
| 557 | **Exact witnesses through negation and hidden supports.** Every fact of a program with `noValue`, `listNotContains`, GeoSPARQL default geometries, head actions or a list of the closure that is not plain is always truncated, and the truncation of a premise marks every fact it reaches. Absence atoms for `noValue`, as F13 defines them, a stratified treatment of negation, and witnesses for default geometries would make more facts exact. | [F18](specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416) | M |
| 558 | **Allocator-exact witness accounting.** Rule plan construction (`Plans::charged`) and deletion-search queues and sets now admit growth through `push_charged` and `insert_set_charged`. Charge the spare capacity of the node list and each fact's support list, plus both tables during table moves, so a run cannot pass `max_memory` by the size of its largest growing container. | [F18](specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416) | S |
| 543 | **Complete witness sets for fixed-point rows.** A row of the fixed-point operator reports the one witness of its recorded derivation and counts one derivation, so a reachable pair with several paths names only one. Keep bounded witness sets by rederivation and report them minimal with the algebra's `report`. | [F13](specs/F13-incremental-views-and-provenance.md#fixed-point-operator) | M |
| 544 | **More path shapes on the fixed-point operator.** Paths with `?`, negated property sets, nested `*` or `+`, and closures in a sequence such as `:a/:b+` are still `recompute` nodes. Compile them to joins and unions around the operator, or to one program over the whole path. | [F13](specs/F13-incremental-views-and-provenance.md#fixed-point-operator) | M |
| 546 | **Seeded path walks.** A path whose ends are both variables walks from every subject of its step, even when a pattern joined with it binds one end to a few values. Seed the walks from those bindings, as magic sets do, and maintain the seeds with the join. | [F13](specs/F13-incremental-views-and-provenance.md#fixed-point-operator) | M |
| 548 | **Faster fixed-point builds.** On Namespace at 200,000 people, building the path view `:p0 :knows+ ?q` took 176 ms against 53 ms when the path was evaluated again, and `?u :partOf* :u0` took 7.7 ms against 2.9 ms, because the operator records a derivation for each reachable node. Its state was up to 11% larger. Build from the query engine's walk and record derivations in bulk, and measure it on forge. | [Writes benchmark](benchmarks/writes/RESULTS.md#property-path-views) | S |
| 241 | **Front coding on three warm DBpedia queries.** Since item 108, `pat-film-predicates` and `pat-film-predicate-list` take about 4% longer with front coding and `top-linked` 1.4% longer, in all 16 pinned rounds on forge. Count their instructions on both builds and remove the cost, or show that it comes from code placement. | [X11](specs/X11-index-compression-and-predicate-patterns.md#item-108-faster-fsst-reads) | S |
| 290 | **Durable write costs.** Preserve synchronization before acknowledgement and compare unsynced commits as a distinct durability class. Revisit serial storage waits and mixed-reader tails only when a material persistent cost or simple broad improvement justifies it, keeping completed read work in the comparison. | [X06](specs/X06-benchmark-coverage.md#outcome) | M |
| 291 | **Guard costs after secondary-key probes.** Recheck the accepted small LUBM and synthetic-query increases with more pinned Intel rounds, particularly LUBM `q10` and `q13` and the microsecond `path-plus` case. Separate instruction cost from code placement and remove any confirmed cost. | [X06](specs/X06-benchmark-coverage.md#secondary-index-probe-spans) | S |
| 292 | **Small costs after pure ASK demand.** Recheck the small accepted changes in SP²Bench `q8`, `q12a`, `q12c` and false and empty controls, together with the pinned small-query checks recorded in X06. Include repeated full join builds when tight resource limits require exact demand. Keep these low priority unless a material persistent cost or a simple broad fix emerges. | [X06](specs/X06-benchmark-coverage.md#pure-ask-comparison-and-small-costs) | S |
| 293 | **Cursor BIND reuse costs and admission follow-ups (v1 core in `D10`, tail in Wave G)** (absorbs 1319). Dense-integer BIND direct indexing (`4d5c50d81`) is in place; confirm the recovery on a quiet Intel host before the `453` merge closes (`D10`). Complete valid multi-thread and eager confirmation preserving the host and both revisions, confirm any small costs of cursor BIND reuse admission, pre-merge commit bisects, the 50M slice shortcut and later reuse follow in Wave G, with 1321–1322 retained as Wave G correctness checks. | [X14](specs/X14-unified-executor/SPEC.md#cursor-bind-reuse-admission-item-293) | M |
| 1082 | **STR of IRIs on all threads with efficiency cores.** With every server thread on a mask of `atlas` that includes its efficiency cores, STR over 65,536 unique IRIs took 174 ms against 49 ms on one pinned core, in the cursor's parallel evaluation of the expression. The mask of the performance cores alone took 45 ms, and one Rayon thread on the full mask took 52 ms. Find whether interning computed terms from several threads or the split decision of the batch evaluation causes it, and fix it. | [X06](specs/X06-benchmark-coverage.md#observed-admission-across-batches) | S |
| 1083 | **Probe cost of cursor BIND reuse.** The sketch of observed admission costs 0.3% to 0.9% on inputs whose keys never repeat, until the sketch fills after about 65,536 rows, and 1% to 2% on inputs whose repetition starts after 65,536 rows. Bound the probe's cost per query, for example by sampling fewer rows once a window shows no repeat, without losing the late-repeat admissions, and recover the cost of `str-stride-8-65536` in item 293’s cost ledger. | [X06](specs/X06-benchmark-coverage.md#observed-admission-across-batches) | S |
| 1321 | **Geometry constructors in cursor BIND reuse.** Each geometry that a constructor such as `geof:buffer` or `spatialF:convertLatLon` builds stays charged until the query ends, so cursor BIND reuse keeps every expression that can construct one out of its map and evaluates it on every row. Release a constructed geometry's charge with its last value, or share one charge among equal geometries, so that a refused miss leaves no charge behind, and then admit these expressions to the map. | [X14](specs/X14-unified-executor/SPEC.md#cursor-bind-reuse-admission-item-293) | S |
| 1322 | **Intra-row retry headroom after a refused BIND miss.** When an unfinished miss in cursor BIND reuse takes a large transient allocation such as decoding a long triple term, interns an intermediate query-local term, and then meets a memory refusal later in the same expression, retrying that unfinished row after releasing the map repeats the transient allocation while the intermediate term remains charged. Release speculative intermediate terms from an unfinished miss, preserve enough intra-row progress to avoid repeating the transient allocation, or restrict admission for such expressions. | [X14](specs/X14-unified-executor/SPEC.md#cursor-bind-reuse-admission-item-293) | S |
| 299 | **Short-query checks after keyed inner groups.** Verify the small Namespace guard increases for `class-predicates`, `exists-join` and `two-hop-count` on a quiet Intel host with matching compilers. Profile and remove any confirmed cost while retaining the keyed ASK and singleton-binding improvements. | [X06](specs/X06-benchmark-coverage.md#short-query-checks-after-keyed-inner-groups) | S |
| 763 | **Remaining cost of checked result output.** On atlas at 100,000 people, the checked eager SELECT writers take 3.9% to 7.9% more server cycles per request than the unchecked writer of `6fba19d6` on `optional-chain`, `order-by-full` and `star-join`, and a build without the front-coded rebuild's per-step admission check keeps most of that difference. `optional-chain` also has 44% more branch misses, which no variant of the check changed. Profile the branch misses of `ScratchRow::load` and the single-key checked decode, and remove the cycle cost that they or another cause hold without weakening admission. | [X14](specs/X14-unified-executor/SPEC.md#checked-result-output) | S |
| 575 | **Two request times per BSBM BI instance.** On forge, BSBM BI `q1`, `q2` and `q5` instances at 10M take one of two times in each server process, such as 11 to 13 ms or 16 to 17 ms for a `q2` instance, under every thread placement and pool size that item 449 measured. Their work runs on the request thread. With request threads on the performance cores, the pooled `q2` median took 15.25 ms against 13.15 ms in one comparison and matched in another. Find what selects the slower time, such as a plan choice, memory placement or code layout, and remove it. | [X06](specs/X06-benchmark-coverage.md#query-threads-on-hybrid-cores) | S |
| 576 | **Thread placement beyond one hybrid host.** Request work keeps to the performance cores of a hybrid processor on Linux while at most one request per performance core is in flight, which was measured only on an Intel Core i5-13500 whose kernel lists its cores in `/sys/devices/cpu_core/cpus` and `/sys/devices/cpu_atom/cpus`. Measure other hybrid processors, other core counts and macOS, where the server does not place threads, and change the placement, its limit or the pool size where another choice measures faster. Start on every CPU the threads that other code starts from a request thread on the performance cores, which inherit those CPUs. | [X06](specs/X06-benchmark-coverage.md#request-placement-under-concurrent-load) | S |
| 577 | **Aging of the quick-query history.** The in-place runner remembers whether each query text's last run was `Quick` or `Slow`, which decides whether its next run starts on the receiving worker or on the blocking pool. The record does not age, so a text whose cost changes after writes keeps its earlier placement until a run of it changes the record. The history holds up to 4,096 texts and forgets all of them at once when a new text arrives after that. Age the records, for example by the commits since they were made, evict the least recently used texts instead of clearing the whole history, and measure the effect on texts whose answers grow. | [X06](specs/X06-benchmark-coverage.md#query-threads-on-hybrid-cores) | S |
| 1080 | **Key sets of EXISTS that an expression rarely reaches.** Both executors probe every row for an EXISTS inside a larger expression before the expression is evaluated, so an IF branch that is rarely taken still builds the pattern's key set. On the laptop at 10.5M quads with one Rayon thread, `exists-rare`, an EXISTS in an IF branch that no row takes, went from 69 to 76 ms eagerly and from 12 to 26 ms streamed. Build the key set and probe only once a row reaches the EXISTS, or decide from the branch's estimated selectivity, and measure on an Intel host. | [X05](specs/X05-streaming-query-execution.md#exists-inside-larger-expressions-2026-11-18) | S |
| 1106 | **EXISTS counters in the cursor's plan outside FILTER.** The cursor's EXPLAIN reports the probes and the rows that reach evaluation by substitution of an EXISTS only on a FILTER, and only in the internal pull path for an eager ASK or LIMIT, so its ordinary streaming SELECT plan, merge OPTIONAL, grouping, extension and ordering show none. Report them on every cursor operator that evaluates an EXISTS. | [X05](specs/X05-streaming-query-execution.md#the-cursors-conditional-merge-optional-2026-11-19) | S |
| 1143 | **Small costs of the cursor's conditional merge.** This line holds small costs on `atlas` that the conditional merge's A/Bs accepted. First, bc647108 against ca1532ba at 10.5M quads with one Rayon thread and `merge_left_join` off, where both builds hash: streamed `knows-fail` took 305.3 ms against 302.5 ms, 0.9% more, with a 95% interval of 1.001 to 1.019 from resampling the medians of the server processes; recheck it on the shipping tip with a separate A/B on one host of the recorded `knows-fail` query with `merge_left_join` disabled, profile the cursor's setup of the hash OPTIONAL and recover the cost or attribute it to code layout by the batch after. Second, on `atlas`, streamed `class-fail` at 10.5M quads and one Rayon thread took 76.12 ms at `fc7b0bb9` and 76.71 ms with `445a7f11` merged into `fc7b0bb9` (tree `40c5aaaf`). The increase was 0.59 ms or 0.78%, with a round-paired 95% ratio interval of 1.0060–1.0112. The candidate's on/off ratio was 1.0005 with an interval of 0.9976–1.0074. Rerun the recorded `class-fail` query on the shipping tip against the same preceding base on quiet `atlas` with both switch settings, profile the common path if the cost persists, and recover the lost time or demonstrate a layout attribution with controlled builds by the end of Batch 57, keeping each host's comparison separate. | [record](benchmarks/memory/records/exists-optional-2026-11-19/README.md), [record 2](benchmarks/memory/records/conditional-merge-atlas-445a7f11/README.md) | S |
| 1144 | **Spooled merge writer charging and audit allowance.** Sealed merge headers now bound reader payload capacity and decompression scratch, while the spooled merge writer in `crates/sparkles-core/src/sparql/cursor/merge.rs` still opens runs with uncharged `query.create` instead of `query.create_charged` and `crates/sparkles-core/tests/heap_audit/cursor_alloc_audit.rs` keeps `SPOOLED_ALLOWED` (`under: 56 KiB`, `over: 136 KiB`). Switch the spooled merge writer to `create_charged`, tighten `SPOOLED_ALLOWED` alongside item 1192 and verify wide incompressible and growing-payload runs under the exact allowance. | [X05](specs/X05-streaming-query-execution.md#the-cursors-conditional-merge-optional-2026-11-19) | S |
| 1182 | **Call order of registered scalars within a batch.** [P03](specs/P03-query-extensions.md#4-volatility-and-optimizer-rules) says that a batch preserves input order, but `Expr::parallel` admits a registered scalar, so a FILTER, a BIND or an OPTIONAL condition that calls one can evaluate a large batch on the worker pool, where its calls have no order. The maintainer decides whether the sentence promises only the order of the arguments within one `call_batch`, which the spec would then say, or the order of the calls of a batch. Under the second reading `Expr::parallel` refuses an expression that calls a registered scalar. | [P03](specs/P03-query-extensions.md#4-volatility-and-optimizer-rules) | S |
| 1197 | **EXISTS key set under a cursor's first batches.** A cursor evaluates an EXISTS per distinct outer key until its batches have shown enough keys to consider a key set, which it declines when the pattern's estimated solutions exceed the memory budget. On the conditional OPTIONAL over `foaf:knows` with an EXISTS condition, the streamed plan executes 1.24 times the instructions of the eager plan with `merge_pair_conditions` on, and the profile places the difference in block decoding outside the merge. Measure the share of the warm-up in that difference, and decide whether the cursor builds the set from the plan's estimate of the outer keys. | [X05](specs/X05-streaming-query-execution.md) | S |
| 1199 | **Batch boundaries that extension code can observe.** A registered scalar, a SERVICE target in the same process, a `work` hook or a cancellation check can share state with the consumer of a query, and through it see how many rows each batch of the query holds. Settings such as `merge_pair_conditions` change those lengths without changing any call of the query's own extensions. Decide whether batch lengths stay outside the extension contract, as the usage guide says, or whether such settings refuse queries whose extensions share state. | [P03](specs/P03-query-extensions.md#4-volatility-and-optimizer-rules) | S |
| 495 | **Cost check of a rejected OPTIONAL probe.** On forge with one query thread, `optional-count` takes 1.9% more server time, about 10 µs, because the probed OPTIONAL counts up to its most worthwhile keys among 30,000 sorted left rows before it declines. Bound the decision by an estimate of the left side's distinct keys where the plan has one, or remove the cost another way. | [X06](specs/X06-benchmark-coverage.md#wave-a-query-losses) | S |
| 862 | **The derived tier's other layout.** The tier keeps the fact row by id once and each order as ids with fence keys, 34 bytes per fact, and pays an indirection for each key a probe or a compaction compares. The layout the plan named first keeps each order as columns of subject, object and id with a position table from id to place, 48 bytes, and compares keys in place. Build it behind the same `Order` interface and measure both on LUBM(100) and OWL2Bench(5) at one thread and all threads, keeping the faster one if its memory still meets the gate. | [F23](specs/F23-reasoner-core/SPEC.md#columnar-derived-tier) | M |
| 863 | **A merge without the triple index.** The derived tier keeps a hash index from triple to fact id for the merge's deduplication and for lookups by triple, about 8 bytes per fact at its load. The sorted orders can answer both, with the merge's candidates sorted and galloped against each predicate's subject order. Measure that merge against the index on the full and incremental runs of LUBM and OWL2Bench, and drop the index if it is no slower. | [F23](specs/F23-reasoner-core/SPEC.md#columnar-derived-tier) | M |
| 864 | **Derived ids without the base tier's offset.** Derived fact ids start after the base tier's facts, so an input of more than `u32::MAX / 2` triples is refused and the planner's estimates read the base tier's size from the id span. Give the base tier one id, read its size from the tier where the estimates need it, and lift the refusal. | [F23](specs/F23-reasoner-core/SPEC.md#columnar-derived-tier) | S |
| 914 | **Ask's schema context in a fresh process.** A `sparkles ask` process computes the schema report and samples the object kinds of the common predicates before its first draft, about 0.5 s on DBpedia 2022.12.01 even with a warm page cache, while a running server keeps both between asks. Keep the report and the sampled kinds of a committed state where a new process can read them, under the same principal, graph, reasoning and commit keys as the in-memory cache, and measure a one-question CLI ask before and after. | [C18](specs/C18-natural-language-questions-and-ingest/OUTCOME.md#ask-median-latency-item-318) | M |
| 937 | **Grouped head probes on short rejecting scans.** A scan whose later steps only check its candidates probes their heads in groups of 16 and goes back to one candidate at a time when a group's probes go unused, but each scan starts grouped again, so a rule that runs many short scans of a few candidates each, whose later checks reject most of them, probes heads it never uses. A scan with one candidate is not grouped, by the count of ids its pieces span, which for a run met in part by an id range counts ids outside the range too. Keep the decision across the scans of one rule's evaluation, or group only scans long enough to repay it, and measure rules with selective joins and rejecting filters. | [F23](specs/F23-reasoner-core/SPEC.md#columnar-derived-tier) | S |
| 940 | **Long rule bodies have order effects that a candidate count does not see.** A probe of every atom order of user rules with bodies of four to six atoms over constant predicates finds 20% of their rule evaluation on LUBM(10), and at least 3% on LUBM(100), in orders whose sampled candidate counts are within a factor of two of the greedy order's, which the planner of item 939 leaves alone. Find what separates those orders, such as the cost of a probe against a scan or the locality of the candidates, and try plans chosen per binding of a schema prefix. | [F23](specs/F23-reasoner-core/SPEC.md#cost-based-planning) | M |
| 941 | **F23 derived-tier and LUBM micro-timing verification** (absorbs 938, 964, 1007, 1046, 1110). Run one matched quiet Intel benchmark sweep after items 836 and 837 settle to verify and recover remaining F23 and F16 costs: OWL 2 RL incremental changes of 100–10,000 triples over a kept closure on LUBM(100) (1.2–2.3× at 1 thread, 0.9–1.7× at 16 threads; profile fully bound checks, `bind_head` by value and base-tier probes), derived-tier full RDFS and OWL 2 RL materialization and ~185 ms kept-closure load on LUBM(100), first-change cold pool cost after fixed-point maintenance, one-thread and 20-thread LUBM(100) relation-lowering and maintenance layout shifts (`perf diff` on hot evaluator symbols), and pinned multi-round recheck of `rdfs/on-read/q7`. | [F16](specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18), [F23](specs/F23-reasoner-core/SPEC.md#columnar-derived-tier) | M |
| 942 | **First changes of a part of the data.** On the same data, the first change of 100 RDFS triples to a university takes 8.0 ms at one thread against 2.7 ms for its undo and 3.0 ms with a closure that also held the explicit facts, and its profile shows whole-block decodes of the store. Two narrower reads of the blocks measured no faster. Build and measure an opt-in in-memory index of the input facts, charged to the memory budget, and state its memory beside its gain. | [F16](specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18) | M |
| 943 | **Investigate the pool of an embedded reasoning run.** A run without `ReasonOptions::pool` evaluates on the global thread pool from the caller's thread, where a server's runs start on a reasoning pool. A small RDFS change took about half the time on a reasoning pool on a laptop with 4 performance cores among 16, while on atlas the two took the same time and OWL 2 RL undos were faster from the caller's thread. Measure small and large runs on hybrid and many-core hosts before deciding whether embedded runs get a process-wide reasoning pool by default, which would change the threads an embedded run uses and keep idle threads in processes that never reason in parallel. | [F16](specs/F16-materialization-at-scale.md#roadmap-follow-ups-2026-10-18) | S |
| 944 | **Sampled planning stops after a deletion and beside binding builtins.** The planner of item 939 keeps the greedy order of every body while the derived tier holds a dead fact, since an order counts a dead fact among its candidates until a compaction drops it, so an incremental run whose deletion removes a derived fact plans as it did before the item. A rule in which a builtin binds a variable that an atom also holds keeps the greedy order too, because the builtin checks a bound variable by value and the atom matches the term. Count and sample live candidates at a bounded cost, admit rules whose builtin can only check, and measure incremental deletions on OWL2Bench. | [F23](specs/F23-reasoner-core/SPEC.md#cost-based-planning) | M |
| 945 | **Sampled planning costs time on runs whose plans do not change.** The planner of item 939 walks every body with a variable predicate with four sampled bindings before it knows that the greedy order is cheap, and each plan decodes the store's blocks it probes anew. On atlas the rules of LUBM(10) under OWL 2 RL take 4 ms longer at one thread by the median of seven paired runs, which is attributed to this planning, 930 to 936 ms in six sampled runs and 970 ms in one against 926 to 933 ms, and it is not visible on LUBM(100) or at 20 threads. Share the decoded blocks and the probes across the plans of an iteration, or decide from the statistics which bodies need no walk, and measure again. | [F23](specs/F23-reasoner-core/SPEC.md#cost-based-planning) | S |
| 1108 | **Generalized facts in explanations of rule programs.** An explanation of a rule program's closure rebuilds its relation facts over the input and inferred graphs, which lack the generalized facts, triples with a literal subject or another term that RDF does not allow. A relation fact derived from one is not rebuilt, and the explanation of a triple that depends on it finds no derivation. Give the explanation the generalized facts that the run saved beside the dataset, or derive them in the rebuild. | [F23](specs/F23-reasoner-core/PLAN.md#phase-6-the-native-n-ary-datalog-core-item-839) | S |
| 1109 | **The OWL rule sets in rule programs.** A rule text with relation atoms or `not` of its own that includes `owl`, `owl-rl`, `owlmini` or `owlmicro` is refused. The OWL rule sets run with the closure operators and Jena's order of list reads, which `owl-rl` keeps on the program path through `Program::ordered`, and a program's own strata and list replay do not keep that order. Admitting the include needs a differential test of the two orders on the OWL 2 RL test data and a cost measurement. | [F23](specs/F23-reasoner-core/PLAN.md#phase-6-the-native-n-ary-datalog-core-item-839) | S |
| 1128 | **`GROUP_CONCAT(DISTINCT …)` over no rows in the reference's Jena reading.** The test-only reference evaluator models the `jena` reading of aggregate errors but not Jena making `GROUP_CONCAT(DISTINCT …)` over no rows unbound, and no note marks that case for a second evaluation. No current comparison reaches it, because the random generator emits no GROUP_CONCAT. Model the case and add a generated GROUP_CONCAT form. Priority is low. | [X14](specs/X14-unified-executor/README.md) | S |
| 1158 | **Run the browser tests against a real server in CI.** No GitHub workflow and no batch gate runs `mise run ui:e2e`, and the Nix workflow leaves the flake's `ui-e2e` check out of its build set, so a change that breaks a browser test against a real server goes unnoticed until someone runs the suite by hand. Run the suite when a change reaches the UI or the server's HTTP surface, in the batch gate or a workflow with the flake's Chromium, and decide whether it runs on every batch or only on those changes. Under a load average of 20 to 50 on an eight-worker local run, `watches.spec.ts` "a subtree watch made in the entity frame", `diff-graph.spec.ts` A12 and `forms.spec.ts` A4 each failed once on a timeout and passed on a rerun, so a CI run needs a quiet host or fewer workers. Priority is low. | [Visualization](visualization/README.md) | S |
| 1240 | **Qualify optional active early stopping in `scripts/timing-kit.py`.** The unified Intel timing, instruction-count and short-query reasoning latency harness is in place, with `EARLY_STOP` currently restricted to `off` or `shadow` in `scripts/timing-kit.py` because active stopping is not yet qualified. Validate active early stopping against past raw rounds and admit the active mode once qualified. | [Benchmarking](BENCHMARKING.md#timing-runs-on-an-intel-host), [F23](specs/F23-reasoner-core/README.md) | S |
| 1004 | **Orders on the tail columns of relations.** A relation of arity three or more stores its first column in the derived tier's row and the rest behind a tail handle, so a join that binds only a column of the tail scans the relation and checks each tail. Build an order per tail column, used by the planner's estimates and by demand's adornments, once a consumer's plans need it. The probe measurement that decides when is in F23's plan. | [F23](specs/F23-reasoner-core/PLAN.md#a-native-n-ary-core-is-a-generalization-of-the-tier-not-a-second-engine) | M |
| 1005 | **Canonical identities for the nulls of existential rules.** The restricted chase makes a fresh blank node for each null, so a program with an existential runs in full on every update and a rerun equals the last one only up to a renaming of its nulls. Give each null a canonical identity, derived from its rule and its trigger's frontier, that maintenance can recompute, so the closure of an existential program can be maintained and a stored null explained without the kept closure. | [F23](specs/F23-reasoner-core/PLAN.md#phase-6-the-native-n-ary-datalog-core-item-839) | M |
| 1006 | **Rules that read lists and call `makeTemp` beside relations.** A program with relations or negated atoms replays a rule that reads lists when list cells arrive, which would make new blank nodes for old instances of a rule that calls `makeTemp`, so such a rule is refused there. Track the list cells an instance reads, so that the replay fires only instances that read a new cell. | [F23](specs/F23-reasoner-core/PLAN.md#phase-6-the-native-n-ary-datalog-core-item-839) | S |
| 981 | **A benchmark report for SHACL rules.** The example `shacl_af_bench` of the reasoner gives the cost of the `shacl-af` evaluator per focus node and round, which item 958's compiled form has to beat, but only the F23 design records its timings. Add a workload under the benchmark index with its method, its run records and their correctness evidence, and link it from F23 and item 958. | [F23](specs/F23-reasoner-core/SPEC.md#shacl-rules-and-spin) | S |
| 986 | **Query-time reasoning for the query page's helpers.** The query page sends its reasoning mode and profile to queries, EXPLAIN, stored queries and downloads, but the Ask bar's checks, the diagnosis of an empty result, and the facet panel take only a boolean and read the materialized inferences under `demand` and `auto`. The graph lenses read asserted edges with `reasoning=false` and check inferred edges with the parameter left out, so the dataset's default rather than the result's mode decides which edges they show as inferred. Carry the mode and profile to these endpoints, with a demand CONSTRUCT test of the lenses. | [F17](specs/F17-query-time-reasoning.md#the-ui-selector), [U10](specs/U10-canvas-lenses.md) | S |
| 1259 | **Exact EL invalidation for self restrictions.** A change to an axiom with `ObjectHasSelf` saturates every context of a kept EL run again, and so does any run whose index holds both self restrictions and individuals. Clear only the contexts with a loop by a subrole of a changed negative self restriction, including loops from reflexive roles and chains, and handle an edit that adds the first self restriction beside individuals or removes the last one, so that such an edit's cost follows the change. | [F24](specs/F24-owl-classification/SPEC.md#outcome) | S–M |

#### Classification costs in item 1028

This ledger is deferred intact to the Wave G post-release performance pass
alongside the F24 DL optimization tail so every confirmed Intel observation is
preserved for post-v1 recovery without blocking v1 release. Measurements from
`atlas` and `forge` stay separate below and are never pooled across hosts. Use
matched `MBX_LEARNED_INCREMENTAL=false` release builds on one quiet Intel host,
verify equal taxonomies and recover or attribute every cell in the Wave G
post-release performance pass under the Intel rules in the
[classification benchmark report](benchmarks/el-classification/RESULTS.md#guarded-horn-rules-with-individuals).

- `ore_ont_13482` on `forge` (one thread, `59834007` against `9390dcc5`,
  `MBX_LEARNED_INCREMENTAL=false`): `970.0` vs `959.0 ms` (`1.0112`, 95%
  interval `1.0033–1.0155`, instructions `1.0000`, cycles `1.0041`, saturation
  `1.0229`). Profile `.text.sparkles_sat` symbol ordering and DSB conflicts on
  `forge` and recover the one-thread layout cost.
- `ore_ont_13482` on `forge` (four threads) and `ore_ont_9855` (one thread):
  run a matched `MBX_LEARNED_INCREMENTAL=false` comparison across `5f3f69c2`,
  `0134cd85` (with and without left-linear chains), `89deb60f`, `9390dcc5` and
  current `main`, confirm `ore_ont_9855` one thread (`0.9925` in phase 4),
  bisect the four-thread drift (`1.0339` against reused `5f3f69c2-o`) and
  recover any confirmed regression.
- Horn-era unchanged-conclusion cohort on `atlas` (`8b311a59` against `48344bca`
  and earlier Horn/EL pairs): GO one thread (`1.0147`, `+4.612 ms`, saturation
  `+2.747 ms`; also recheck GO without the repeated-universal search on `forge`,
  `1.002–1.007`), `ore_ont_10951` EL-only one thread (`1.0071`, `+0.056 ms`),
  `ore_ont_1370` (`1.016`), `ore_ont_16744` (`1.015`), ChEBI lite (`1.009` 1t,
  `1.019` 4t), `ore_ont_10073` (`1.005` 4t) and `ore_ont_3836`. Compare stages
  in clean matched builds on top of the page-aligned layout and remove
  confirmed generated-code or layout costs.
- EL saturation build regressions on `atlas` (item 990's build, formerly tracked
  under item 1012): `ore_ont_10140` (`1.149` 1t, `1.103` 4t), `ore_ont_6952`
  (`1.150` 1t, `1.083` 4t) and `ore_ont_11460` (`1.097` 1t, `1.058` 4t), with
  round ratios within `0.05` of each other and the extra time inside EL
  saturation outside the attempt's tests (reproduced with `--dl-attempt-work 0`
  at `1.07–1.15` on `wally`). Remeasure on top of item 722's page-aligned
  layout, isolate the worker-loop cost and remove it in the Wave G post-release
  performance pass.
- Disjunctive-attempt time outside final Horn saturation (`ore_ont_9663`,
  `ore_ont_14817` and `ore_ont_8737`) and warm runs of small ORE 2015 DL files
  (1.8–4 ms cohort on `atlas`): time the disjunctive attempt and small-file
  warm/cold stages on matched builds and recover any persistent regression.

#### Query costs in item 1754

In Wave D (`D10`), recovery targets the genuine >5% algorithmic regressions
and unresolved Stage 5 kept-path costs below before the `453` merge (deadline
`2026-12-31`): `Vocab::decode_block_with` (Batch 20B), `expr-order-key`
(`1318`), eager `SUM` (`1099`), eager `minus` (`1252`), streamed
`optional-chain` (`1202`), streamed `optional-count` (`1203`, `1.056×`),
streaming `str-pair-colleague` (`1088`), `optional-cond`/`distinct-join`
(`873`), `path-plus` (`1201`), streamed `values-star` (`1160`), and the
unresolved Stage 5 kept-path costs (`1074` and `1162`), followed by a single
post-`453` re-baseline. The remaining confirmed sub-5% and layout-only entries
stay intact below with a target milestone of the Wave G post-release
performance pass once the `453` merge settles. Measurements from `atlas` and
`forge` are kept separate below and are never pooled across hosts.

On `atlas`, the three-pair isolating bisect (four A,B,B,A rounds, 20 counted
requests per query and process, server CPU 2, client CPU 3,
`RAYON_NUM_THREADS=1`, user-space instructions only) isolated all four flagged
unbounded lines from the full-range screen
([atlas-1193-unbounded-summary.md](benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-1193-unbounded-summary.md))
to Batch 20B (`55cfccef0..b802e9941`, with `Vocab::decode_block_with` in
`d9aa59fdc` as the leading candidate,
[atlas-bisect-1-batch20b-summary.md](benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-1-batch20b-summary.md)),
while Batch 20A (`b802e9941..3d6b3da29`, item 1193,
[atlas-bisect-2-batch20a-1193-summary.md](benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-2-batch20a-1193-summary.md))
and post-Batch 20A (`3d6b3da29..b6365e2e8`,
[atlas-bisect-3-post-20a-summary.md](benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-bisect-3-post-20a-summary.md))
each returned zero flags within the instruction noise floor (`0 of 8 flagged`,
`verdict: clean`). The first recovery attempt (`a7de39ac7`, reverted in
`25ab01a58`,
[atlas-verify-1754-a7de39ac7-summary.md](benchmarks/synthetic/records/step4-baseline-b6365e2e8/atlas-verify-1754-a7de39ac7-summary.md))
is recorded in
[Performance experiments not adopted](PERFORMANCE-EXPERIMENTS.md#storage-and-indexes).
Named recovery for the `atlas` Batch 20B lines: isolate `d9aa59fdc` within
`55cfccef0..b802e9941` and replace the backward-propagation path for isolated
skips in `Vocab::decode_block_with` (or the confirmed Batch 20B culprit) with a
separate non-closure monomorphized single-pass loop without extra branching
inside the hot checked plain decoder, confirming every line with matched quiet
Intel elapsed-time A/B comparisons and confidence intervals by 2026-12-31
before Wave D executor integration.

- `order-by-full` on `atlas` (`55cfccef0` vs `b802e9941`, 1t): auto
  instructions read `1.0223` (`+2.23%`, 95% interval `1.0222–1.0225`, CPU-time
  B/A `1.033`) and streaming instructions read `1.0224` (`+2.24%`,
  `1.0222–1.0224`, CPU-time B/A `1.034`), matching the full-range `55cfccef0`
  vs `b6365e2e8` readings (`1.0222` / `1.0221`, CPU-time B/A `1.060`).
- `optional-chain` on `atlas` (`55cfccef0` vs `b802e9941`, 1t): auto
  instructions read `1.0093` (`+0.93%`, 95% interval `1.0092–1.0095`, CPU-time
  B/A `1.026`) and streaming instructions read `1.0094` (`+0.94%`,
  `1.0093–1.0096`, CPU-time B/A `1.029`), matching the full-range `55cfccef0`
  vs `b6365e2e8` readings (`1.0095` / `1.0094`, CPU-time B/A `1.068` / `1.064`).
- `star-join` on `atlas` (`55cfccef0` vs `b802e9941`, 1t): auto instructions
  read `1.0126` (`+1.26%`, 95% interval `1.0125–1.0127`, CPU-time B/A `1.026`)
  and streaming instructions read `1.0133` (`+1.33%`, `1.0131–1.0134`, CPU-time
  B/A `1.018`), matching the full-range `55cfccef0` vs `b6365e2e8` readings
  (`1.0127` / `1.0133`, CPU-time B/A `1.008` / `1.021`).
- `distinct-join` on `atlas` (`55cfccef0` vs `b802e9941`, 1t streaming):
  streaming instructions read `1.0029` (`+0.29%`, 95% interval `1.0027–1.0034`,
  CPU-time B/A `1.023`), matching the full-range `55cfccef0` vs `b6365e2e8`
  reading (`1.0023`, CPU-time B/A `1.014`).

Separately on `forge`, `scripts/x08-gates/latency.sh` (`RAYON_THREADS=1`,
`55cfccef0` vs `b6365e2e8`, streaming mode, shared store, 20 rounds × 300 timed
requests,
[forge-x08-sub03-gate.log](benchmarks/synthetic/records/step4-baseline-b6365e2e8/forge-x08-sub03-gate.log)
and
[forge-x08-not-exists-gate.log](benchmarks/synthetic/records/step4-baseline-b6365e2e8/forge-x08-not-exists-gate.log))
passed all ten sub-0.3 ms queries with one small real cost above the 0.5 µs
Intel noise floor (`subquery-agg`). The ten 12-thread sub-0.3 ms execution
cells flagged in the matched four-arm matrix
([forge-ab-55cfccef0-b6365e2e8-record.json](benchmarks/synthetic/records/step4-baseline-b6365e2e8/forge-ab-55cfccef0-b6365e2e8-record.json))
were not run under `RAYON_THREADS=1` `latency.sh` and stay pending 12-thread
confirmation below. Named recovery for the `forge` lines: bisect `subquery-agg`
across `55cfccef0..b6365e2e8` with instruction counts and quiet `forge`
`x08-gates/latency.sh` confirmation (or attribute to code layout with aligned
functions), and run a quiet `forge` 12-thread confirmation on the pending
sub-0.3 ms cells in the Wave G post-release performance pass.

- `subquery-agg` on `forge` (`55cfccef0` vs `b6365e2e8`, streaming,
  `RAYON_THREADS=1`): base `0.1606 ms`, ratio `1.0072` (`+0.72%`, 95% interval
  `1.0025–1.0139`, `+1.16 µs`, same-build ratio `0.9998`, passes the 2% latency
  gate).
- Pending 12-thread sub-0.3 ms `exec` confirmation on `forge` (`55cfccef0` vs
  `b6365e2e8`, matched `base-streaming` vs `tip-streaming` in
  `forge-ab-55cfccef0-b6365e2e8-record.json`, not covered by `RAYON_THREADS=1`
  `latency.sh`): `subquery-agg` (`0.1503` to `0.1639 ms`, `1.090`, `+13.6 µs`;
  wall `1.080`), `minus` (`0.2492` to `0.2543 ms`, `1.020`, `+5.1 µs`),
  `optional-count` (`0.1527` to `0.1571 ms`, `1.029`, `+4.4 µs`), `not-exists`
  (`0.2706` to `0.2738 ms`, `1.012`, `+3.2 µs`), `star-lookup` (`0.0902` to
  `0.0933 ms`, `1.034`, `+3.1 µs`), `count-all` (`0.0076` to `0.0081 ms`,
  `1.066`, `+0.5 µs`; wall `1.127`), `class-predicates` (`0.0079` to
  `0.0081 ms`, `1.025`, `+0.2 µs`; wall `1.067`), `predicate-counts` (`0.0071`
  to `0.0073 ms`, `1.028`, `+0.2 µs`), `class-predicate-list` (`0.0057` to
  `0.0058 ms`, `1.018`, `+0.1 µs`) and `distinct-obj` (`0.0063` to `0.0064 ms`,
  `1.016`, `+0.1 µs`).

Confirmed one-thread slower observations from valid `atlas` cells (`5369883f`
against `fbe62c12`, 1.05M triples, native JSON; 28 observations across 13
queries under the repository's real-cost classification, all with zero
user-space instruction-increase flags at one thread, kernel instructions
unavailable; formerly item 1680). Named recovery: time an aligned-function pair
on `atlas` and recover or attribute every line in the Wave G post-release
performance pass.

- `class-predicate-list` on `atlas` (`5369883f` against `fbe62c12`, 1t):
  execution reads `1.0240` streaming (`+21.5 µs`, `1.0200–1.0285`), `1.0274`
  default (`+24.5 µs`, `1.0226–1.0312`) and `1.0302` eager (`+26.9 µs`,
  `1.0276–1.0329`), at `0.9994–1.0000` user-space instructions.
- `class-predicates` on `atlas` (`5369883f` against `fbe62c12`, 1t): execution
  reads `1.0228` streaming (`+20.8 µs`, `1.0206–1.0269`), `1.0261` default
  (`+23.7 µs`, `1.0211–1.0322`) and `1.0238` eager (`+21.7 µs`,
  `1.0190–1.0294`), at `0.9995–1.0000` user-space instructions.
- `distinct-join` on `atlas` (`5369883f` against `fbe62c12`, 1t): execution
  reads `1.0128` default (`+44.9 µs`, `1.0094–1.0169`) and `1.0144` eager
  (`+50.6 µs`, `1.0083–1.0175`), while streaming is faster (`0.9951`), at
  `0.9993–0.9996` user-space instructions.
- `group-avg` on `atlas` (`5369883f` against `fbe62c12`, 1t): execution reads
  `1.0104` streaming (`+32.6 µs`, `1.0074–1.0121`), `1.0073` default
  (`+23.1 µs`, `1.0060–1.0094`) and `1.0112` eager (`+39.3 µs`,
  `1.0063–1.0157`; eager wall `1.0072`, `+35.0 µs`, `1.0005–1.0197`), at
  `0.9996–0.9998` user-space instructions.
- `lang-filter` on `atlas` (`5369883f` against `fbe62c12`, 1t): execution reads
  `1.0065` streaming (`+8.4 µs`, `1.0056–1.0080`), `1.0059` default (`+7.7 µs`,
  `1.0042–1.0069`) and `1.0046` eager (`+6.0 µs`, `1.0038–1.0057`), at
  `0.9998–1.0000` user-space instructions.
- `two-hop-count` on `atlas` (`5369883f` against `fbe62c12`, 1t): execution
  reads `1.0116` streaming (`+30.7 µs`, `1.0085–1.0165`), `1.0121` default
  (`+32.1 µs`, `1.0082–1.0153`) and `1.0102` eager (`+26.9 µs`,
  `1.0085–1.0122`; eager wall `1.0077`, `+30.0 µs`, `1.0035–1.0170`), at
  `0.9992–1.0000` user-space instructions.
- `export-500k` on `atlas` (`5369883f` against `fbe62c12`, 1t): streaming reads
  `1.0020` wall (`+336.5 µs`, `1.0014–1.0054`) and `1.0120` execution
  (`+5.0 µs`, `1.0026–1.0155`), and default reads `1.0047` wall (`+805.0 µs`,
  `1.0023–1.0052`), while one-thread eager wall is faster (`0.9847`) and
  user-space instructions are `0.9979–0.9989`.
- `expr-order-key` on `atlas` (`5369883f` against `fbe62c12`, 1t streaming):
  execution reads `1.0334` (`+36.8 µs`, `1.0314–1.0351`; default and eager
  faster; cpu-time `0.994`, user-space instructions `0.9998`).
- `expr-agg-arg` on `atlas` (`5369883f` against `fbe62c12`, 1t streaming):
  execution reads `1.0058` (`+11.1 µs`, `1.0043–1.0070`; wall noise `1.0014`;
  user-space instructions `0.9996`).
- `optional-count` on `atlas` (`5369883f` against `fbe62c12`, 1t streaming):
  execution reads `1.0105` (`+5.8 µs`, `1.0072–1.0144`; user-space instructions
  `0.9978`).
- `range-topk` on `atlas` (`5369883f` against `fbe62c12`, 1t streaming):
  execution reads `1.0080` (`+4.3 µs`, `1.0068–1.0096`; user-space instructions
  `0.9990`).
- `star-join` on `atlas` (`5369883f` against `fbe62c12`, 1t streaming):
  execution reads `1.0077` (`+11.2 µs`, `1.0029–1.0127`; user-space
  instructions `0.9996`).
- `order-by-full` on `atlas` (`5369883f` against `fbe62c12`, 1t default):
  execution reads `1.0048` (`+196.4 µs`, `1.0004–1.0108`; wall faster `0.9982`;
  user-space instructions `0.9992`).
- Sub-0.3 ms eager `latency.sh` entries on `atlas` (`5369883f` against
  `fbe62c12`, 1t eager, 12 rounds × 200 requests, clean user-space instructions):
  `path-plus` (`1.0501`, `+0.59 µs`, `1.0319–1.0642`, FAIL), `types-grouped`
  (`1.0736`, `+0.57 µs`, `1.0542–1.0833`, FAIL) and `minus` (`1.0104`,
  `+3.82 µs`, `1.0079–1.0136`). Diagnostic 2 ms spinner-floor wall-time checks
  (`count-all` `1.3369`, `predicate-subjects` `1.0454`, `distinct-obj` `1.0170`,
  `path-plus` `1.0145`) and unresolved `5369883f..dcdf4726` observations across
  17 queries (`group-avg`, `path-plus`, `contains`, `regex-iri`, `subquery-agg`,
  `types-grouped`, `distinct-join`, `minus`, `employee-docs`, `class-predicates`,
  `class-predicate-list`, `lang-filter`, `range-topk`, `expr-agg-arg`,
  `optional-chain`, `order-by-full`, `two-hop-count`) require clean interleaved
  Intel pairs without the spinner floor in the Wave G post-release performance
  pass.

Additional confirmed per-query slowdowns and recovery gates carried from
pre-Wave-D X14 and C31 commits (each kept with its host, commit pair, named
recovery and milestone, never pooled across hosts; the `D10` >5% algorithmic
entries and unresolved Stage 5 kept-path costs keep the Wave D `2026-12-31`
merge gate (taking precedence over the `<0.3 ms` cutoff for `distinct-join`
`873` and `values-star` `1160`), while sub-5% entries, microsecond-scale
`<0.3 ms` queries such as items 856 and 1255, equal-instruction layout shifts
such as item 1161, and within-noise instruction leads such as item 1246 target
the Wave G post-release performance pass):

- Eager `SUM(?s * 2)` (`SELECT (SUM(?s * 2) AS ?c) WHERE { ?p a ex:Researcher ;
  ex:salary ?s }`) on `forge` (`59d29b40` against `92371f0f`, 10.5M triples,
  1t; formerly item 1099): `57.9` vs `49.7 ms` (`1.16–1.17×` in 3/3 rounds,
  with `main` matching `59d29b40`; streamed `1.013×`, and streamed `group-avg`
  on `forge` 10.5M 12t `eda22fce..bccc5f7b` `1.022×` in 8/8 rounds). Named
  recovery: bisect items 826 and 678, profile the grouping accumulator and
  recover by 2026-12-31.
- Streaming `str-pair-colleague` on `forge` (`3a8b7adb` against `c0948014`,
  1.05M triples; formerly item 1088): `+4.2%` (`1.042×`) 1t and `+6.5%`
  (`1.065×`) 12t. Named recovery: bypass floor lookups when hit rates are low
  using the stored predecessor prefix and checked single-key walk, verified
  with the
  [forge commands](specs/X14-unified-executor/SPEC.md#forge-confirmation-for-item-1088)
  by 2026-12-31 before changing this query path further.
- Checked-admission small costs (item 1136; formerly item 1255), named recovery:
  profile both builds and move unneeded admission work off the unchecked path
  until reruns show no real cost in the Wave G post-release performance pass:
  - `expr-bind-group` on `atlas` (`895c820b` vs `6dbf2a08`, 1.05M, 1t): `1.012×`
    (`0.366` vs `0.361 ms`, 8/8 rounds; `1.009×` vs `189e40f1`; `+1.4%` insns).
  - `predicate-counts` on `atlas` (`895c820b` vs `6dbf2a08`, 1.05M, 1t):
    `1.105×` (`5.40` vs `4.89 µs`, 16/16 rounds).
  - `predicate-counts` on `forge` (`b47b582b` vs `6dbf2a08`, 1.05M, 1t):
    `1.153×` (`5.89` vs `5.10 µs`, 16/16 rounds).
  - `path-plus` on `forge` (`b47b582b` vs `6dbf2a08`, 1.05M, 1t): `1.087×`
    (`13.07` vs `12.03 µs`, 16/16 rounds).
  - `predicate-subjects` on `forge` (`b47b582b` vs `6dbf2a08`, 1.05M, 1t):
    `1.096×` (`7.70` vs `7.02 µs`, 16/16 rounds).
  - Streaming `order-by-full` on `forge` (`6dbf2a08` against `b47b582b`, 10.5M,
    12t): `1.010×` execution in 4/4 rounds (wall `0.983`).
  - `class-predicate-list` and `class-predicates` on `forge` (`b47b582b` vs
    `6dbf2a08`, 10.5M, 12t): `1.025–1.034×` (`10.41–10.90 ms`) in both modes,
    slower in every paired epoch.
- Shared-scan costs (formerly item 1063), named recovery: bisect batches 30–32
  and recover scan overhead in the Wave G post-release performance pass:
  - `root-scan` and streaming `export-500k` on `atlas` (`4e9185f1` vs
    `9acd6d74`, 1t): `+1–2 µs` server execution ([Atlas run](benchmarks/engine/runs/2026-11-19-shared-scan-atlas/README.md)).
  - Streamed `export-500k` on `forge` (`bccc5f7b` vs `eda22fce`, 1.05M, 1t):
    `1.032×` execution in 12/12 rounds.
- Batch 37–46 query costs (formerly item 1253), named recovery: bisect counted
  queries merge by merge and time aligned-function pairs for the EXISTS-mask
  code-layout lines in the Wave G post-release performance pass:
  - `wally` (`23626cdc` vs `bccc5f7b`, 1.05M, 1t instruction flags booking
    Intel timing): `expr-agg-arg` (`+0.8%` eager, `+1.4%` streamed), `group-avg`
    (`+0.5%` eager, `+0.7%` streamed), eager `optional-count` (`+0.5%`) and
    eager `subquery-agg` (`+0.4%`).
  - Streamed `minus` on `atlas` (`a9a237b7` vs `6dbf2a08`, 10.5M, 12t):
    `1.015×` (`+39 µs`, 95% CI `1.008–1.027`).
  - Streamed `minus` on `atlas` (`a9a237b7` vs `6dbf2a08`, 1.05M, 1t): `1.008×`
    (`+2 µs`, 95% CI `1.002–1.015`).
  - Streamed `group-avg` on `atlas` (`a9a237b7` vs `6dbf2a08`, 1.05M, 1t):
    `1.006×` (`+21 µs`, 95% CI `1.003–1.010`).
  - Streamed `export-500k` on `atlas` (`a9a237b7` vs `6dbf2a08`, 1.05M, 12t):
    `1.017×` (`+6 µs`, 95% CI `1.004–1.033`).
- Stage 5 sub-0.3 ms, leaf-cursor and history timestamp-lookup costs (formerly
  item 1074; governed by the X14 Stage 5 rules in
  [X14 SPEC](specs/X14-unified-executor/SPEC.md#acceptance-gates): cumulative
  costs per sub-0.3 ms query stay at most `2%` or `0.5 µs` across Stage 5 and a
  query at that cap accepts no further cost until recovered; costs are classed
  by profile into coexistence vs kept-path, unprofiled costs count as
  kept-path, kept-path costs must be recovered within two batches or block
  further changes to that query path, and drift from `cc94ac7f` beyond recorded
  lines is bisected and fixed forward at once):
  - Leaf-cursor vector confirmations on `forge` (`9df856f3` against `bccc5f7b`,
    [vector-eager.md](benchmarks/synthetic/runs/2026-11-18-leaf-cursors-ab-forge-9df856f3/confirm/combined/vector-eager.md)
    and
    [vector-streaming.md](benchmarks/synthetic/runs/2026-11-18-leaf-cursors-ab-forge-9df856f3/confirm/combined/vector-streaming.md)):
    `q-ef-128` (`1.0060×`, `+1.33 µs` eager; `1.0069×`, `+1.58 µs` streaming),
    `q-ef-64` (`1.0118×`, `+1.29 µs` eager; `1.0114×`, `+1.27 µs` streaming),
    `q-ef-32` (`1.0092×`, `+0.65 µs` eager FAIL; `1.0132×`, `+0.99 µs`
    streaming FAIL), `q-ef-16` (`1.0117×`, `+0.61 µs` eager; `1.0162×`,
    `+0.91 µs` streaming FAIL), `q-ef-256` (`1.0056×`, `+3.19 µs` streaming)
    and `q-exact-true` (`1.0012×`, `+12.95 µs` eager). Named recovery: profile
    the cursor vector leaf wrapper and recover unresolved kept-path costs under
    the Stage 5 two-batch gate (`D10`, `2026-12-31`), deferring only residual
    layout-only items to the Wave G post-release performance pass.
  - History timestamp-lookup lines on `forge` (`2233637a..01b46ba1`): `+0.46%`
    to `+1.13%` across `commit-warm`, `time-warm-first-one`,
    `time-warm-first-two`, `time-warm-cross-one`, `time-warm-cross-two`,
    `time-uncached-one` and `time-uncached-two` (listed per query in the
    [X14 Outcome](specs/X14-unified-executor/SPEC.md#streamed-service-text-and-history-readers)).
    Named recovery: profile checked history cursor control polls and
    timestamp-index lookups and recover unresolved kept-path costs under the
    Stage 5 two-batch gate (`D10`, `2026-12-31`), deferring only residual
    layout-only items to the Wave G post-release performance pass.
- Streamed join and string-filter drift on `forge` (`71c277b0` vs `cc94ac7f`,
  1.05M triples, 1t, slower in 12/12 rounds; formerly items 1202–1204):
  - Streamed `optional-chain` (`1.081×`, `D10` >5% gate, deadline `2026-12-31`):
    profile hash build and gather in the cursor join (item 825 range) and
    confirm 10.5M and 12t cells on `forge`.
  - Streamed `optional-count` (`1.056×`, `+4.4%` insns, `D10` >5% gate,
    deadline `2026-12-31`): profile merge count and bounds kernels (item 825
    range).
  - Streamed `regex-iri` (`1.034×`) and `lang-filter` (`1.029×`, Wave G
    post-release performance pass): count and profile both filters across
    `9d640e9c..3668db16` (checked vocabulary decode).
- Expression order-key and serialization costs on `atlas` (`e4c89483` against
  `e98fbbe1`, 1.05M triples; formerly item 1318): `expr-order-key` (`1.703` vs
  `1.129 ms` exec 1t; `1.816` vs `1.218 ms` exec and `1.308×` wall 12t),
  `export-500k` (`1.067×` wall 1t and `1.076×` wall 12t, flat exec) and
  `expr-agg-arg` (`1.087×` wall 12t). Named recovery: profile `expr-order-key`
  and `expr-agg-arg` against item 1308 strict-decode accounting and recover
  before the item 453 merge (2026-12-31).
- Eager `minus` and streamed `optional-chain` drift on `forge` (`23626cdc`
  against `cc94ac7f`; formerly item 1252): eager `minus` `1.17–1.20×` exec in
  all four cells (`0.31–3.9 ms`, flat against `bccc5f7b` so the change lies in
  `cc94ac7f..bccc5f7b`) and streamed `optional-chain` `1.10–1.35×`. Named
  recovery: count both queries merge by merge in `cc94ac7f..bccc5f7b` with
  `mise run bench:request-insn`, time the culprit on one Intel host if flat,
  and recover by 2026-12-31.
- Hashed streamed conditional OPTIONAL and `distinct-join` on `atlas` (item
  825's join-kernel library against the build before it, recorded with batch 17
  merge `06ca04ef5`; formerly item 873): hashed streamed `optional-cond.rq`
  (with `merge_left_join` off) at 1M people (`47.3` vs `43.4 ms`, `+9.0%`) and
  `distinct-join` at 100k people (`0.24 ms`, `+7.0%`). Named recovery: profile
  both against the shared join kernels and restore earlier times before the item
  453 merge (`D10` >5% gate, `2026-12-31`).
- Fixed join-kernel cost on tiny queries on `forge` (formerly item 856): the
  initial Intel join-kernel screen put `count-all`, `distinct-obj`,
  `predicate-counts` and `predicate-subjects` `+7–17%` (`+0.3–0.7 µs` server
  time, unchanged wall time); the pinned `forge` check (`8baa5686` against
  `321508fe`, pre-item-825 `main`, 22–24/24 rounds slower;
  [pinned summary](benchmarks/synthetic/runs/2026-11-18-post-push-pinned-forge-8baa5686/pinned-summary.txt))
  confirms `+0.26–0.35 µs` across `count-all` (`+6.4%`), `distinct-obj`
  (`+6.9%`), `predicate-counts` (`+8.2%`) and `predicate-subjects` (`+4.3%`),
  plus `distinct-obj` `+0.50 µs` vs `f854145b`. Named recovery: profile
  per-operator cursor state and code layout on Intel and recover or attribute
  in the Wave G post-release performance pass.
- Spill work cost on `expr-order-key` on `forge` (`c88c5969` against
  `5453f9d0`, 10.5M triples, 16/16 rounds; formerly item 499): `expr-order-key`
  `1.035×` server time (`distinct-join` `1.004×`). Named recovery: capture
  plans, profile shared cursor buffer accounting and bisect item 85 commits in
  the Wave G post-release performance pass.
- Mode-neutral sort-key cost on streamed `expr-order-key` on `forge`
  (`be727388` against the final Stage 4 build at 10.5M triples, 12t, 4 rounds
  each order; formerly item 680): `1.045×` (`+0.49 ms` of `10.8 ms`; `1.019×`
  at 1.05M). Named recovery: profile cursor sort over dense integer slots and
  per-distinct key evaluation and recover in the Wave G post-release performance
  pass.
- Dependency-refresh `expr-order-key` cost on `forge` (`6d55f1e6..6724abe9`,
  matched-build control; formerly item 748): `1.104797` to `1.120524 ms`
  execution (`+1.4%`, HTTP wall unchanged). Named recovery: attribute and
  recover on the combined source while preserving parser and numeric repairs in
  the Wave G post-release performance pass.
- Batch 30–32 `path-plus` and `subquery-agg` costs on `atlas`
  (`9acd6d74..4e9185f1`; formerly item 1201): automatic `path-plus` `+14.5%` and
  `subquery-agg` `+0.6–1.3%` ([Atlas run](benchmarks/engine/runs/2026-11-19-shared-scan-atlas/README.md)).
  Named recovery: bisect merges across batches 30–32 (including items 1039 and
  1063) and recover `path-plus` before the item 453 merge (`D10` >5% gate,
  `2026-12-31`), with sub-5% `subquery-agg` in the Wave G post-release
  performance pass.
- Streamed per-request leaf-cursor costs of item 829 on `forge` (`9df856f3`
  against `bccc5f7b`, 1t; formerly item 1160;
  [small-streaming](benchmarks/synthetic/runs/2026-11-18-leaf-cursors-ab-forge-9df856f3/confirm/combined/small-streaming.md)):
  six streamed synthetic queries `1.3–5.2%` slower, three under `0.3 ms` and
  over the item 1074 cap (`employee-docs` `1.0388×` / `+1.59 µs`, `star-lookup`
  `1.0320×` / `+2.02 µs`, `values-star` `1.0515×` / `+1.02 µs`), alongside
  `distinct-join` `1.0351×` and `lang-filter` `1.0278×`, with five running
  `0.6–1.9%` more instructions on `stanley`. Named recovery: profile what the
  cursor adds to the streamed per-request path and recover `values-star` and
  instruction-attributed kept-path overhead before the item 453 merge (`D10`
  >5% / item 534 gate, `2026-12-31`), deferring sub-5% residual items to the
  Wave G post-release performance pass.
- Equal-instruction leaf-cursor costs on `forge` (`9df856f3` against
  `bccc5f7b`, 1t; formerly item 1161): `lang-filter`, `regex-iri`, `contains`
  and eager `distinct-join`, `star-join`, `minus` and `star-lookup` `+0.6–2.8%`,
  plus streamed `predicate-counts` `+16%` curl wall time. Named recovery:
  profile on `forge`, move join-loop alignment lines to item 696, and recover
  remaining costs in the Wave G post-release performance pass.
- Text, geo and vector leaf-cursor costs on `forge` (`9df856f3` against
  `bccc5f7b`; formerly item 1162): vector searches `+0.1–1.6%` server time in
  12 ABBA rounds, eager `q6-touching-counties` 1t `+1.2%` and eager `q-ef-64`
  1t `+8.0%` client wall time. Named recovery: profile leaf-cursor operator
  overhead and recover unresolved kept-path vector server-time costs under the
  Stage 5 two-batch gate (`D10`, `2026-12-31`), deferring residual layout-only
  and client-side observations to the Wave G post-release performance pass.
- Unplaced filter and join costs from items 678, 1069 and 1140 (formerly item
  1089): on `forge`, item 678 (`7e272f4d..75a70587`) and item 1069
  (`c0948014..174de1f8` on the 37-query 1t screen and `c0948014..3a8b7adb` on
  12t `str-filter-two`) leave `+0.2–2.9%` 1t costs and `+1.4%` 12t
  `str-filter-two` plus sub-0.3 ms `employee-docs`, `star-lookup` and `minus`
  leads; on `atlas` (`a643de75..329f82f9`), six 1t observations at unchanged or
  lower instruction counts with eager `str-pair-colleague` awaiting confirmation
  (full per-query list in [X14 Outcome](specs/X14-unified-executor/SPEC.md#outcome)).
  Named recovery: profile on Intel, move join-loop alignment lines to item 696,
  and recover kept-path costs in the Wave G post-release performance pass.
- Stage 4 eager filter and aggregate costs on `forge` (`005df56d..b4d59853` at
  10.5M and `005df56d..d1f3d8b5` at 1.05M, 12t, unchanged after item 679;
  formerly item 682; listed in
  [X14 Outcome](specs/X14-unified-executor/SPEC.md#per-query-costs-after-stage-4)):
  at 10.5M, eager `subquery-agg` `1.040×`, `lang-filter` `1.026×`, `regex-iri`
  `1.021×` and `expr-bind-group` `1.020×`; at 1.05M, eager `regex-iri`
  `1.055×`, `lang-filter` `1.048×`, `contains` `1.036×` and `expr-bind-group`
  `1.029×`. Named recovery: count instructions for eager parallel-map
  collector, decoded-column and per-piece key-filter charges and remove
  unneeded eager work in the Wave G post-release performance pass.
- Storage consolidation Phase 5 query leads on `atlas` (`d05e6b9d` against
  `5f3f69c2`, 1t; query half of item 1246): streamed `optional-chain` at 1.05M
  `1.063×` client wall time and `lang-filter` at 10.5M `1.08–1.09×` with
  instruction counts within noise. Named recovery: confirm on `forge` matrix and
  profile or align functions if `1.05×` or more holds in every round in the Wave
  G post-release performance pass.
- Tiny-query server-time rise on `forge` (`142cd28f..8798c2db`, 16 pinned
  rounds; formerly item 306;
  [serialization results](benchmarks/engine/RESULTS.md#the-cost-of-result-serialization)):
  `count-all` `5.3` to `6.0 µs` and `distinct-obj` `3.6` to `4.2 µs` (client
  wall within `1.2%`, `-11%` total HTTP instructions). Named recovery: measure
  execution and plan bookkeeping separately from serialization, distinguish
  instruction cost from code placement, and recover in the Wave G post-release
  performance pass.

### Graph-interaction UI

These items finish a set of graph-interaction features whose first phases are in place.
Rows that need backend work name it first.

| # | Item | Spec | Size |
|---|---|---|---|
| 746 | **Standalone desktop application.** Require demonstrated local-dataset and remote-server demand, then qualify installers and web UI parity with one shell. Consider replacement only after measured performance and feature parity. | [U13](specs/U13-desktop-application/README.md) | L |
| 101 | **Visual query builder, Phase 3.** `UNION`, `GRAPH`, inline `VALUES`, `MINUS` and `FILTER NOT EXISTS` join the editable subset, and **Build a query** opens the pane from a class of the Explore overview. | [U08](specs/U08-visual-query-builder.md#outcome) | L |
| 120 | **The validation overlay on the quality record.** Once item 31 Phase 1 records the guard's results per commit, add `focus=` to `GET /$/validation/{ds}/results` and read the record at the head instead of validating. | [U07](specs/U07-data-quality-and-schema-diagram.md#outcome) §11 | S |
| 121 | **Conclusive previews of a suggested fix.** Let a dry run name focus nodes to validate in full against the candidate state, so that the overlay can say a fix resolves a result while other results remain. | [U07](specs/U07-data-quality-and-schema-diagram.md#outcome) §11, [C15](specs/C15-write-previews.md) | S |
| 140 | **Linked views remainder in the UI (v1 core in `F5`, tail in Wave G).** For v1 (`F5`), add the branch selector for Explore's map and facets and count date facets by month for short spans. Leiden embedding-map coloring (`Shift+M`) and the mobile full-screen facet tab follow in Wave G. | [U11](specs/U11-linked-views.md#outcome) | M |
| 141 | **Frame times of the linked views on a GPU.** Run U11's A9 frame-rate and lasso targets in a Playwright performance project on a GPU runner, since they were measured only in software rendering. | [U11](specs/U11-linked-views.md#outcome) | S |
| 142 | **Projections on disk and for partial callers.** Decide whether to write projections beside the index in a versioned file, and whether to serve a projection filtered to what a caller can read instead of answering `403`. | [U11](specs/U11-linked-views.md#10-open-questions) | M |
| 491 | **Pair searches for a few bound targets.** A source with several bound targets runs one search from the source for unweighted queries and for weighted queries without `path:maxLength`, while a search from both ends per pair settles far fewer nodes when the targets are few and distant. Choose between them from the number of targets and the work of the first pair searches, and keep one search from the source for many targets. | [F07](specs/F07-path-search.md#every-cheapest-path-from-both-ends-2026-10-31) | S–M |
| 492 | **Weighted cycle spurs from both ends.** Yen's unbounded weighted spur searches that close a cycle through the source still run Dijkstra's algorithm from one end. Give the search from both ends of item 277 Yen's banned nodes and edges and use it for these spurs. | [F07](specs/F07-path-search.md#every-cheapest-path-from-both-ends-2026-10-31) | S |
| 493 | **Exact weighted ties at any range of weights.** Costs are double-double sums, which are exact only while a path's weights lie within a factor of about 2^28 of each other, so with wider weights two equally cheap paths can rank apart and `path:allShortest` misses one. Decide ties with an exact accumulator, or verify near-ties by an exact sum, in both searches. | [F07](specs/F07-path-search.md#every-cheapest-path-from-both-ends-2026-10-31) | S–M |
| 610 | **IRI policies on the server.** Keep the IRI policy of new entities per dataset or graph on the server, with a minting service that reserves sequence numbers, through the resource catalog of C30. The ontology editor keeps its policy in the browser, so two editors can mint the same sequence IRI and only the collision check stops the second. | [U12](specs/U12-ontology-workbench/SPEC.md#outcome), [C30](specs/C30-resource-catalog/README.md) | S |
| 611 | **Branch write grants in the UI.** The server should answer the caller's effective level on a branch, and the UI should use it. `/$/whoami` reports a level per dataset, so a caller with read access on `main` and write access on `dev*` sees the ontology editor and other editing pages read-only on a development branch. | [U12](specs/U12-ontology-workbench/SPEC.md#outcome) | S |
| 657 | **A persisted entity search index.** Each branch builds its entity search index at its first search after the server starts, which takes about 1.3 s for ChEBI lite on atlas while that search waits. Build the indexes of open datasets in the background at start, or persist them in a versioned format that refuses versions it does not know, and measure which costs less. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-search) | S–M |
| 658 | **Entity search at a past commit and with inferences.** The entity search reads the head of a branch and refuses `at` and `inferences`. Search a retained commit through a temporary index, and include the kinds and labels that reasoning infers, such as inferred classes and SKOS concepts typed through sub-properties. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-search) | M |
| 659 | **Word segmentation in entity search.** The entity search splits words at spaces, punctuation, camel case and digits, so a Japanese, Chinese or Thai label matches only as a whole text or a prefix of it. Segment such labels with the dictionaries of the text index. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-search) | S |
| 660 | **One entity search across the ontology pages.** The ontology editor's tree filter uses the entity search, while the thesaurus editor's label search scans labels for a substring and DL Query completes entity names on its own. Move them to `GET /$/ontology/{ds}/search`, which ranks and tolerates typos at ChEBI's size. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-search) | S |
| 769 | **A separate discussion store.** Discussion threads are Web Annotation RDF in an ordinary named graph on the branch, so each comment is a commit, appears in history and exports, needs `write` and is refused on protected branches. Offer an optional store outside versioning that keeps comments out of the branch's history and exports and accepts them on protected branches under their own permission, with the same Web Annotation format. | [U12](specs/U12-ontology-workbench/SPEC.md#discussions), [C31](specs/C31-checks-and-protected-merges/SPEC.md#outcome) | M |
| 765 | **Blank-node changes in entity history.** The entity frame's History view finds commits through the change log's triples that name the entity, so a commit that changed only the blank nodes of a restriction or an annotated axiom is not listed. Follow the entity's blank-node structures, for example by recording the named roots of changed blank nodes, so every commit that changes an axiom about the entity is listed. | [U12](specs/U12-ontology-workbench/SPEC.md#entity-history) | S–M |
| 751 | **Navigation after an entity is removed.** Handle an outstanding tree reveal's not-found response when the selected entity has been deleted. Preserve selection and revision pins, normal reveals and cancellation when the view changes. | [U12](specs/U12-ontology-workbench/SPEC.md#outcome) | S |
| 772 | **Import map in reasoning runs.** A reasoning run resolves `owl:imports` through its own `locationMapping` and the graphs its IRIs name, while ontology reads also consult the dataset's import map and the resource catalog's vocabularies. Let a run read through the same targets, recording them in its inputs so that a map change makes the materialization stale. | [U12](specs/U12-ontology-workbench/SPEC.md#import-resolution) | S |
| 782 | **More of the XML catalog standard.** A catalog upload reads `uri` entries only and skips `rewriteURI`, `nextCatalog`, `system` entries and entries under an `xml:base`. Read the rewrite and base entries into prefix entries of the import map, and follow a `nextCatalog` that is part of the upload. | [U12](specs/U12-ontology-workbench/SPEC.md#import-resolution) | S |
| 783 | **Per-branch import maps.** The import map belongs to the dataset, so every branch and every read of an earlier commit uses the current map. Decide whether a branch keeps its own map or a versioned copy, so that a session branch can change where imports resolve without changing main. | [U12](specs/U12-ontology-workbench/SPEC.md#import-resolution) | M |
| 770 | **Bulk edits of large ontologies.** The Bulk edits tab reads every annotation assertion or `SubClassOf` axiom of the graph into the browser and refuses a graph with more than 100,000 of either, and one edit changes at most 1,000 values or classes. Find matches on the server, page the changes and split a larger edit into bounded commits that undo can take back together. | [U12](specs/U12-ontology-workbench/SPEC.md#bulk-edits) | M |
| 771 | **Batched entity kinds.** A bulk move checks the kinds of up to 1,000 listed entities from their `rdf:type` values, so an entity that the ontology's lenient read types only by its use, such as an untyped individual or a data property known from its assertions, can be moved under a class. Add a route that answers the lenient kinds of many IRIs at one commit, with grants and a bound, and use it for the check. | [U12](specs/U12-ontology-workbench/SPEC.md#bulk-edits) | S |
| 1655 | **Graph-precise governance.** A governed vocabulary takes its whole release branch, so one branch has at most one vocabulary and its `graphs` list only describes it. Govern several vocabularies on one branch by the graphs a change touches, with each request reviewed by the roles of the vocabularies whose graphs it changes. | [U12](specs/U12-ontology-workbench/SPEC.md#vocabulary-governance) | M |
| 1656 | **Governed vocabularies and the resource catalog.** A governed vocabulary of a dataset and a C30 catalog vocabulary of the server are separate records. Link a governed vocabulary to its catalog entry, so the catalog shows its review state and released versions. | [U12](specs/U12-ontology-workbench/SPEC.md#vocabulary-governance) | S–M |
| 1657 | **Notifications of reviews.** A change request's reviews, approvals and merges are seen only by reading the request. Send them through the C21 outbound notifications, and tell the author and reviewers of a request when its state changes. | [U12](specs/U12-ontology-workbench/SPEC.md#vocabulary-governance) | S–M |
| 1658 | **More surfaces for governance.** Vocabularies are created, changed and removed only through the HTTP API, change requests through the API and the workbench, and the CLI, MCP and the bindings only meet the merge refusal. Add vocabulary administration to the workbench, commands, tools and binding methods for both, and re-check the group and role approvals of OIDC and proxy accounts when the provider can be asked again. | [U12](specs/U12-ontology-workbench/SPEC.md#vocabulary-governance) | M |
| 1659 | **The changes of a request in the review page.** The workbench's Change requests page shows a request's history and approvals, and its changes are read through the branch diff. Show the diff of the source against the release branch inline, with the entities it changes linked to the ontology editor. | [U12](specs/U12-ontology-workbench/SPEC.md#vocabulary-governance) | S–M |
| 628 | **Tagging documents with concepts.** Suggest a thesaurus's concepts for ingested documents from their labels and embeddings, with review, as EDG's tagger does, through the C18 ingest pipeline. | [U12](specs/U12-ontology-workbench/SPEC.md#candidate-phases) | M–L |
| 706 | **The remaining forms of the browser's edit mode.** Edit SKOS-XL labels and collection members on a browser page, and give property assertions, keys and property chains forms of their own instead of the add row of any axiom. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-edit-mode) | S |
| 707 | **A fast first preview on large ontologies.** A browser page's first dry run waits for the axioms route to open the whole ontology, about 5 s for GO on a debug build. Map only the axioms an edit touches, or keep the opened ontology warm per branch, so the first preview answers as fast as later ones. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser-edit-mode) | M |
| 1630 | **Store-wide co-editing delta broadcasts.** Live co-editing deltas currently broadcast only from `POST /$/ontology/{ds}/axioms` and `DELETE /$/ontology/{ds}/entity`, while other write routes reach open pages through the commit feed. Broadcast entity deltas from the store's commit notifier so pattern apply, rename, imports, revert, SPARQL Update, Graph Store, patch, upload and branch merges update subscribed co-editing rooms directly. | [U12](specs/U12-ontology-workbench/SPEC.md#real-time-co-editing) | M |
| 1631 | **Query-pool memory admission for co-editing recomputations.** Historical delta recomputations in `CoeditHub` are bounded by a concurrency semaphore, stream cancellation, a 20-second deadline and delta byte budgets, but do not yet acquire a query memory pool grant. Charge masked and multi-graph recomputations to the server's query memory pool grant so large historical diffs share the same memory admission limit as queries. | [U12](specs/U12-ontology-workbench/SPEC.md#real-time-co-editing) | S |
| 723 | **One resource page for any IRI.** Browse's term page could serve instances as well as classes, properties and concepts, with the sections that fit each kind, and Explore would become the canvas workspace that opens those pages. Decide once the design review of item 633 has settled. | [Web UI](visualization/ontology-workbench.md#browse-and-the-workbench) | M |
| 724 | **Prefixes from the document itself.** The UI's Prefixed IRI form uses the dataset's prefix map and the conventional prefixes. Also use the `@prefix` lines of the loaded documents, kept per graph, so a term shows under the prefix its source chose. | [Web UI](visualization/README.md#app-shell) | S |
| 736 | **The cold OWL mapping (quiet Intel release confirmation).** Cold OWL mapping optimizations and a 1M-class cache landed in `E9` Part 1. Confirm release-build timing and memory on ChEBI lite and 1M-class taxonomies on a quiet Intel host. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser) | S |
| 737 | **Drawn-graph runs and the validation overlay past 1,500 nodes.** Explore draws up to 5,000 nodes of the held graph in the WebGL view, but a lens that runs an algorithm on the drawn graph stops above 1,500 nodes and the validation overlay checks the first 1,500. Run them on the drawn budget, or on the held graph through the memory store's projection, and say which nodes a result covers. | [Web UI](visualization/explore-and-query.md#explore) | M |
| 738 | **The WebGL view's badges and time slider.** The WebGL view draws the validation badges but does not take clicks on them, and it colours the nodes the time slider adds or removes where the Cytoscape view fades them. Make the badges clickable and fade the colours over a frame budget. | [Web UI](visualization/explore-and-query.md#explore) | S |
| 739 | **The cost of an Explore expansion at 16,000 to 100,000 held nodes.** Each expansion rebuilds the drawn graph, the facets and the lens inputs from the held graph, which took about 1.1 s of main-thread work for each of 183 expansions at 16,303 held nodes, and the held graph costs about 5 KB of heap a node. Update the drawn graph by the nodes that an expansion adds, keep the facets as counters, and measure 50,000 and 100,000 held nodes. | [Web UI](visualization/explore-and-query.md#explore) | M |
| 740 | **Explore's WebGL view on a graphics card.** The pan and zoom of 5,000 drawn nodes took 350 ms a frame at the median, but only in software WebGL in headless Chromium, where the force layout and the drawing share the processor. That figure needs a measurement on a host with a graphics card before it is treated as real. Measure the view there, stop the layout while the camera moves if it still stalls, and choose the default budget of drawn nodes from the frame times. | [Web UI](visualization/explore-and-query.md#explore) | S |
| 741 | **Opening a class far into a wide level.** The hierarchy route pages a level from its start, so a link to a class at row 47,000 of 100,000 children reads 47 pages, which took 15.7 s in the interactive time and 8.4 MB. Give the route a page around a named child, so that the tree reads the page that holds the selection. | [U12](specs/U12-ontology-workbench/SPEC.md#ontology-browser) | S |
| 742 | **Screenshots of the changed views.** After the ontology reasoning UI is qualified, use the shared screenshot pipeline with pinned state for Explore's filter panel, group node and WebGL view and the Workbench trees. Publish them in the visualization guide. | [Web UI](visualization/explore-and-query.md#explore) | S |
| 1045 | **Card order on the one-column term page.** On a phone and at about 900px the Browse term page puts the inferred-hierarchy card above the counts and the definition, because it has no `order` rule like the Metadata and Hierarchy cards. Give it the same rule so it follows them. | [Web UI](visualization/ontology-workbench.md#ontology-browser) | S |
| 689 | **Palette commands on the remaining pages.** Register command palette commands on the Explore, Similar, Memory, Embedding, Backups, Server and Tokens pages, such as opening a resource, a lens or a review item, and give their own search fields to `/`, as the Query, Ontology and Thesaurus pages do. | [Web UI](visualization/README.md#app-shell) | S |
| 690 | **One keymap for page shortcuts and the palette.** Use the shared keymap for the displayed bindings. Exercise real page shortcuts and verify every binding appears in the palette. Item 689 adds missing commands. | [Web UI](visualization/README.md#app-shell) | S |
| 638 | **Large thesauri in the thesaurus editor.** The concept tree reads at most 2,000 narrower concepts of a concept and 5,000 roots of a scheme, and the label search scans every label for a substring and answers its first 100 matches. Page the levels of the tree and search labels through the full-text index with ranking. | [U12](specs/U12-ontology-workbench/SPEC.md#thesaurus-editor) | M |
| 639 | **Mappings across datasets in the thesaurus editor.** A mapping's target in another dataset is shown by its IRI, and the relations tab lists the mappings a concept states and not those other concepts state about it. Read the target's labels from its dataset and list the inverse mappings beside the stated ones. | [U12](specs/U12-ontology-workbench/SPEC.md#thesaurus-editor) | S |
| 640 | **SKOS-XL label relations.** The thesaurus editor edits SKOS-XL labels and their literal forms but not `skosxl:labelRelation` links between labels, such as acronyms and their expansions. | [U12](specs/U12-ontology-workbench/SPEC.md#thesaurus-editor) | S |
| 641 | **SKOS rules beside a dataset's own shapes.** Installing the SKOS shapes as a write guard replaces the dataset's guard, so a dataset cannot enforce its own shapes and the SKOS rules together. Let a guard combine several shapes sources, such as stored shapes and the built-in SKOS shapes. | [U12](specs/U12-ontology-workbench/SPEC.md#thesaurus-editor), [C10](specs/C10-write-time-validation.md) | M |
| 642 | **Commit preconditions for general editing forms.** Scoped form requests and the thesaurus editor's notes and members forms now target a single stored graph with branch-and-head checks (`412dbaddc`, `371cddf29`). Extend `If-Match` commit preconditions to unscoped editing forms, and let scoped thesaurus forms work under partial graph grants where authorized. | [U12](specs/U12-ontology-workbench/SPEC.md#thesaurus-editor), [U02](specs/U02-shape-driven-forms/README.md) | S |
| 662 | **Faster DL queries outside EL.** EL instance queries now reuse item 590's kept classification with assertions, while a query outside OWL 2 EL still copies the ontology into memory for the RL rules each time. Keep the RL copy between queries of one commit. | [U12](specs/U12-ontology-workbench/SPEC.md#dl-query) | S |

| 285 | **Explain intensional query result cells.** Offer a Why? action on a result row when the query's triple pattern was intensional, carrying the row bindings into the existing explanation panel. | [F18](specs/F18-explanations-and-entailment-diffs.md#outcome) | S–M |
| 286 | **Why-not explanations for unbound query patterns.** Extend target patterns beyond a ground triple so `why_empty` can explain a failing intensional pattern with unbound variables, without inventing constant values. | [F18](specs/F18-explanations-and-entailment-diffs.md#outcome) | M |

## Tier 5: backlog

These items are smaller or narrower. Each has a design sketch in the linked spec.

| # | Item | Spec | Size |
|---|---|---|---|
| 45 | **Branches and cross-server cloning.** Remote branch relinking from the CLI and cross-server clone and archive transfer remain. Verify chosen-commit contents, blank identities, prefixes, configuration and lineage, with no destination published on a failed transfer. | [F09](specs/F09-branches-and-merges.md#roadmap-follow-ups-2026-10-12), [C06](specs/C06-clone-to-sandbox.md#completion-path) | M |
| 47 | **Rust client.** Typed schema reports, statistics, stored queries, backup listings, snapshot and branch metadata and mutations, and bounded JSON diffs are available. Typed change feeds, clones, merges, search, reasoning, validation and settings remain, along with proactive rate-limit pacing and environment and saved-credential integration tests. | [P02](specs/P02-rust-client.md#roadmap-follow-ups-2026-10-12) | S–M |
| 910 | **Revisit the per-pattern choice of `reasoning=auto`.** A pattern under `auto` reads a materialization that can answer, since a derived pattern still reads the inferred graph and a derivation costs at least an index read of the same facts. Once a separate derived layer (item 9) or another store makes reading inferences costlier than an index probe, measure the read and derivation estimates that EXPLAIN shows against query times and choose per pattern where deriving is cheaper. | [F17](specs/F17-query-time-reasoning.md#outcome), [F16](specs/F16-materialization-at-scale.md) | S |
| 1212 | **Contain Rust callback panic payloads during dispatch.** Use the payload handling from guarded destruction at the property, aggregate and scalar dispatch boundaries. Verify that a panic in `PropertyStream::next` returns a callback execution error when the panic payload's destructor also panics. | [P03](specs/P03-query-extensions.md#outcome) | S |
| 913 | **The query-time reasoning setting in the bindings.** Rust programs read and change a dataset's query-time reasoning setting with `Dataset::query_reasoning` and `Dataset::set_query_reasoning`, and HTTP clients with `/$/reason/{ds}/query`, while the Python, JVM and Node.js bindings have no call for it. Add the setting to each binding beside its reasoning handle, with the setting's JSON shape. | [F17](specs/F17-query-time-reasoning.md#outcome), [P06](specs/P06-library-admin-api.md) | S |
| 444 | **Linter reach.** Lint N-Triples and N-Quads documents larger than memory in bounded memory, as the formatter streams them. Lint SHACL query literals in the line formats, JSON-LD queries under `@index` maps, and the queries and fixes of JSON-LD documents over 8 MiB or beyond the probe budget. Lint embedded query literals that are skipped today because their holder is ambiguous, such as the same query text on two blank nodes, by mapping parsed terms to source spans. Decide whether a query that resolves only through the document's own prefixes, which validation rejects, gets a finding of its own. | [X04](specs/X04-linter.md#linter-extensions-item-48-part-b) | S |
| 49 | **Write previews.** Local `update --dry-run` is available. Remaining work covers local `load`, `patch` and `infer`, remote CLI admission, UI previews beyond CSV import and merge, `If-Match` for updates beyond the reviewed representation, read-only servers and costly bulk previews. | [C15](specs/C15-write-previews.md#roadmap-follow-ups-2026-10-12) | S–M |
| 401 | **Views in in-memory clones.** A persistent clone carries the source's view definitions paused, but an in-memory clone carries none, as it carries no stored queries. Seed the clone's view runtime with the captured definitions, paused with the reason `cloned`, through every binding that adopts an in-memory clone. | [F05](specs/F05-snapshot-repositories/OUTCOME.md#recovery-of-managed-definitions), [C06](specs/C06-clone-to-sandbox.md#completion-path) | S |
| 567 | **Shared compiler outputs for the binding checks.** `py:lint`, `jvm:lint`, `node:lint` and the binding tests compile `sparkles-core` and about 350 dependencies in their own Cargo workspaces, where 44 of the shared crates, among them `serde`, `syn`, `tokio`'s HTTP stack and `sparkles-core` itself, get other features than in the root workspace's Clippy and test builds, so nothing is reused. Matching the root's features from the bindings' manifests would compile server features into the wheels and the addon. Measure a shared feature-unification crate, or Clippy of the bindings as non-default members of the root workspace, against the binding checks' time on a gate host. | [DEVELOPMENT](DEVELOPMENT.md#checks-a-batch-selects) | S–M |
| 568 | **Optimized sparkles-core test builds in the whole gate.** At `opt-level = 1`, `sparkles-core`'s own tests ran in two thirds of the time on atlas, but a change to the crate took 400 s to rebuild and test against 345 s, so the setting was not kept ([experiments](PERFORMANCE-EXPERIMENTS.md#loading-and-builds)). Measure a whole-workspace gate at both levels, for one batch that changes `sparkles-core` and one that does not, since the other crates' tests also run its code, and adopt it if the gate's ci half is shorter. | [DEVELOPMENT](DEVELOPMENT.md#testing) | S |
| 1243 | **Less redundant work in CI and the batch gate.** `test:bench-scripts` runs its script tests one process per module, eight at a time, and takes no task-cache sources, because its tests read most of the tracked tree and the Git state. A Boat CI job often compiles about 650 crates again, because its target outgrows the worker's 40 GiB store budget and the collection that follows empties the shared store. Measure and remove such repeated builds and runs, following the Cargo build performance guide, without dropping any check the gate makes and without changing the release or screen build configuration. | [DEVELOPMENT](DEVELOPMENT.md#batch-gate) | S |
| 569 | **Parallel crash images.** After the splits of the slowest tests, the four full-text crash image tests of `power_loss.rs` and `crash_images_keep_every_acknowledged_commit` are the longest in a full run, at 148 to 190 s on a 20-core gate host, followed by the first part of the heavy-key spill join at 130 s. Each crash image test replays one writer's log through a model and checks images in order, so a split must share the writer run and the model state. Split them only if a replay from a recorded log keeps every image and assertion. | [DEVELOPMENT](DEVELOPMENT.md#testing) | S |
| 564 | **A partitioned gate test step.** The batch gate's ci half runs every nextest share on one host, because the gate hosts cannot reach each other. Let the gate driver relay the archive that the ci half builds to a second idle gate host or an admitted Boat worker with `mise run test:partitioned`, and adopt it only if the gate's test step measures shorter after the transfer. | [DEVELOPMENT](DEVELOPMENT.md#partitioned-test-runs) | S |
| 677 | **Incremental reuse in the build configuration.** Timed binaries are built with `MBX_LEARNED_INCREMENTAL=false`, since one local release build that reused Boxington's learned incremental state for `sparkles-core` had a `.text` section about 2% smaller than a fresh compile of the same commit and ran `expr-agg-arg` in cursors 12% slower at 10.5M with 12 threads on atlas. Record in the build configuration whether a build reused incremental state, so that `bench-gate.py compare` and `bench-gate.py build-config` can refuse a mixed pair. | [BENCHMARKING](BENCHMARKING.md#rewrite-gates) | S |
| 656 | **A narrower `--changed` selection for OWL changes.** `sparkles-core` depends on `sparkles-owl` only for reading and writing functional-style syntax in `io.rs`, so any change under `crates/sparkles-owl` selects about twelve packages and most of the workspace's tests. Move that conversion behind a crate that `sparkles-core` does not need, or teach `scripts/changed-crates.py` that the edge carries only the syntax modules, and check that the selection still catches every test that a nightly full gate fails. | [DEVELOPMENT](DEVELOPMENT.md#batch-gate) | S |
| 500 | **Larger CI runners measured.** Run CI and the binding workflows with `SPARKLES_RUNNER_LARGE` and `SPARKLES_RUNNER` set on the chosen provider. Record each job's time, the cache restore and save, memory and swap use, and the starts and cost per push. Then choose the runner sizes and `SPARKLES_TEST_SLICES`. | [DEVELOPMENT.md](DEVELOPMENT.md#larger-runners) | S |
| 774 | **Node addon reuse of the CI caches.** With the rust-cache entry and the object store restored and no Rust change, the Node workflow's native job still spends about 5 min on the addon and 5 min on the debug server, where the JVM natives take 16 s. Find with `mbx explain` and `mbx analyze` what the napi build and the server build miss, such as a changed environment, the shim path or the server's dependencies outside the addon's rust-cache cleanup, and fix it or record why it cannot be reused. | [DEVELOPMENT.md](DEVELOPMENT.md#caches) | S |
| 1078 | **A smaller server candidate store.** The server candidate build saves no Boxington store, because its store of about 3.4 GB pushed the CI test build's caches out of GitHub's 10 GB repository cache. Without it the build step takes about 35 min on GitHub's runner instead of about 22 min. Measure a store of the dependencies alone, or one under a lower `MBX_GC_MAX_SIZE`, and keep it if the repository cache still holds every workflow's newest entries with room for one push. | [DEVELOPMENT.md](DEVELOPMENT.md#server-artifact-candidates) | S |
| 51 | **ARQ.** Parallel LATERAL, user DESCRIBE handlers, and the remaining client options and builder methods. Sparkles does not evaluate `shortest(…)`, and ARQ does not either. | [G06](specs/G06-arq-query-extensions.md#roadmap-follow-ups-2026-10-12) | M |
| 52 | **History (v1 core in `F2`, tail in Wave G).** For v1 (`F2`), deliver pin rebasing, snapshot text-index restore from backup and concurrent indexed snapshot builds while RDF commits continue. Per-quad periods, change feeds per graph, reconstruction of expired states and history of settings follow in Wave G. | [F06](specs/F06-snapshots-and-point-in-time.md#roadmap-follow-ups-2026-10-12) | M |
| 53 | **Inference settings.** Input-graph and RDFS settings in the UI, the remaining RDFS-on-read surfaces, and controls for the import policy. | [C08](specs/C08-inference-freshness.md#roadmap-follow-ups-2026-10-12) | S–M |
| 55 | **Completions and OpenAPI.** Dynamic and Nushell completions, and an OpenAPI "try it" page with named schemas. This follow-up is outside the completion of formatting, linting and command-line tools. | [X03](specs/X03-openapi-and-completions.md#roadmap-follow-ups-2026-10-12) | S–M |
| 74 | **RDF Patch.** Patches with several transactions applied as several commits, blank-node identity across datasets, and patch logs. | [F10](specs/F10-replication.md#roadmap-follow-ups-2026-10-12) | M |
| 76 | **Jena integration completion.** Complete assembler bodies, direct Graph Store naming per dataset, JVM metrics and batched fallback graph patterns. Expand the standalone HTTP harness to its full accepted cases, and record decisions for optional JVM module, allocator and transaction extensions. | [G08](specs/G08-fuseki-configuration.md#roadmap-follow-ups-2026-10-12), [P04](specs/P04-jvm-bindings/OUTCOME.md#remaining-integration-contract) | M |
| 79 | **Nonnegative weighted betweenness.** Define zero-weight path counting and validate an algorithm before extending the current finite, strictly positive domain. This optional extension is outside the completion path of paths and graph algorithms. | [F14](specs/F14-graph-algorithms.md#nonnegative-weighted-betweenness-semantics) | M–L |
| 80 | **Positive-weight numerical robustness.** Extend the refused mixed-scale domain and define approximation guarantees for distances and path counts in weighted betweenness. This optional extension is outside the completion path of paths and graph algorithms. | [F14](specs/F14-graph-algorithms.md#positive-weight-numerical-robustness) | M–L |
| 92 | **Per-crate Nix builds.** Compare the crate2nix prototype with Crane under matched settings, measure which crates rebuild after source changes, and validate packaging and platforms before deciding whether to migrate. | [X13](specs/X13-per-crate-nix-builds.md) | S–M |
| 762 | **Boat worker and remote-CI hardening (Wave G)** (absorbs 803, 813, 814, 858, 1092, 1169, 1170). Shared remote-CI contracts preserving denominators, reruns, thresholds, worker records and job/lease/stop closure, worker-side Boat gate-unit expiry from a fixed deadline, pruning saved files below the 111 GB restore cap, host-memory admission for 13 GiB screen builds on resumed 16 GiB workers, keying `scripts/remote-ci.sh` results by start ID on reserved storage with inactive-unit directory cleanup and lighter LTO and debuginfo screen profile experiments. | [Remote executors](REMOTE-EXECUTORS.md) | M |
| 848 | **Cold-open measurements of `vocab.idx` v2 key and digest checks.** Sparse index version 2 (`SPKVIDX2`, feature `vocab-idx-digest`) now verifies the SHA-256 entry digest and every group boundary key and offset at open (`96c43752c`). Measure cold-open time on the 10.5M and billion-scale indexes under the Boat or Intel query screen. | [X16](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) | S |
| 847 | **Required index structures without an `Option` (Intel timing gate).** Required `Arc<Segments>` and `Sparse` structures with empty-index directories and validated budgeted offset lookups have landed (`E11`). Confirm read paths under `bench:insn` and a quiet Intel query screen before acceptance. | [X16](specs/X16-storage-consolidation/SPEC.md#phase-1-first-release-format-cutoff-item-479) | S |
| 1060 | **Re-measure server unit-test compile memory after crate extraction.** `sparkles-openapi`, `sparkles-lsp`, `sparkles-runtime` and `sparkles-mcp` were extracted from `sparkles-server` (`a0ce442d6`), reducing the monolithic binary that previously peaked at 11.4 GiB under the 12 GiB Boat worker cap. Re-measure peak `rustc` RSS for workspace unit-test builds at full parallelism and split further only if the margin under 10 GiB remains insufficient. | [Remote executors](REMOTE-EXECUTORS.md) | S–M |
| 1134 | **Write-screen A/A noise qualification on Boat or local hosts.** Retired Namespace scripts, `nsc-*` names, `SPARKLES_NSC_*` settings and variadic `mise.toml` quoting are resolved, and `scripts/writes-remote.sh` targets local Linux and admitted Boat workers. Record the live `bench:remote-writes` A/A noise qualification and `delay-us` calibration on an admitted Boat worker or local host for F13 write-path comparisons. | [Benchmarking](BENCHMARKING.md#write-screens), [Remote executors](REMOTE-EXECUTORS.md) | S |
| 399 | **Build and benchmark tooling upkeep.** Check Nix shell evaluation on toolchain or flake lock changes and derive Boxington pins from `mise.toml`. Retain normalized benchmark records, manifests and checksums with digest-backed raw storage. | [DEVELOPMENT](DEVELOPMENT.md#continuous-integration), [BENCHMARKING](BENCHMARKING.md) | S |
| 527 | **Quiet-host F05 A5 backup lock-hold confirmations.** Determinism fixes across backup, compaction, group commit, JSON-LD lint and CLI spill tests and retry removal from `.config/nextest.toml` are in place. Run both ignored quiet-host F05 A5 p99 < 5 ms lock-hold tests: `backup_capture_p99_lock_hold_under_concurrent_writes` in `crates/sparkles-backup/src/restore/tests.rs` and `capture_p99_lock_hold_under_concurrent_writes` in `crates/sparkles-core/src/store/backup.rs`. | [DEVELOPMENT](DEVELOPMENT.md#known-flaky-tests), [X09](specs/X09-group-commit-by-default.md) | S |
| 190 | **Per-query cost of OWL 2 RL derivation on demand and `auto` dispatch (v1 core in `D11`, tail in Wave G)** (absorbs 532, 911, 912, 923). Built-in program caching, half-cache overlay guarding (`tables::overlay_fits`) and direct `AutoReasoner` profile/extras checks are in place. Confirm LUBM 10u demand latency and `reasoning=auto` dispatch overhead over fresh materialization on a quiet Intel host while preserving F17 A2 equivalence (`D11`). Equality stage tables and the rule index, exhaustive schema-completeness rule remainder work, bounded temporary closure for tiny positive-feedback views, the cache size default and a quiet Intel interleaved A/B of the specialization tautology filter (recording the outcome in `PERFORMANCE-EXPERIMENTS.md` either way) follow in Wave G. | [F17](specs/F17-query-time-reasoning.md#outcome), [Reasoning results](benchmarks/reasoning/RESULTS.md#query-time-reasoning-latency) | M–L |
| 227 | **Disclosure guards in circuits.** Circuits treat the graphs a C22 guard protects as unreadable, because a request decides a guard at its own snapshot. A view principal or live reader whose footprints prove a reports graph does not see it. Circuits need a guard decision that a pass can update as the footprints change. | [F13](specs/F13-incremental-views-and-provenance.md#outcome) | M |
| 230 | **PostgreSQL and DuckDB sources for mappings.** The `postgres` and `duckdb` connection kinds of F19 §4.4 with secret references, the outbound policy for PostgreSQL hosts, the R2RML test cases on PostgreSQL in CI, and acceptance examples A1 and A10. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | M |
| 233 | **A Mappings page in the web UI** that lists stored mappings, edits them, runs them with a dry run first and shows the last run. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#8-stored-mappings) | M |
| 234 | **Stored mapping runs as tasks.** Runs longer than 10 seconds become tasks of `/$/tasks` with progress and cancellation, as F19 §2.2 describes. A run is one request. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | S–M |
| 450 | **CSVW processing rules at the command line and over HTTP.** The library reads metadata and cells leniently with `Options.lenient` and `csvw::parse_with`, warning and using the default as CSVW specifies. `sparkles csv`, `sparkles load` and uploads still read strictly. A `--csvw-errors warn` option and a `csvwErrors` upload parameter would expose the mode and report its warnings. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#131-conformance-and-equivalence) | S |
| 236 | **The remaining SPARQL functions in function maps,** such as the date, numeric and term functions, as `urn:x-sparkles:fn:` functions. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | S |
| 237 | **Parquet sources in object stores** (`s3`, `gcs`, `azure`) through `object_store`, as F19 §4.4 lists. Parquet files are read from the local disk. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | M |
| 238 | **Template lookups that keep the dataset's blank nodes.** A lookup that binds an existing blank node writes a new one, because the loader scopes blank node labels per file. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | S–M |
| 239 | **JSON numbers with their source lexical form,** as F19 §4.2 asks. serde_json prints a non-integral number in its own form. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | S |
| 404 | **Python mapping run controls.** `Dataset.run_mapping` and `Dataset.mappings.run` take no cancellation token or timeout and wait without Python's signal handlers, so Ctrl-C cannot stop them. Pass the token and deadline as write options, as the JVM and Node.js runs do. | [F19](specs/F19-mappings-and-virtual-graphs/SPEC.md#outcome) | S |
| 405 | **One test hook for binding control phases.** The JVM algorithm write and Node.js statistics tests each use their own file-based handshake, built into the binding under a test feature, to pause at a progress boundary. A shared library hook would replace both. The JVM probe's deadline-forwarding check compares the deadline with itself. | [P04](specs/P04-jvm-bindings/SPEC.md#outcome), [P05](specs/P05-node-bindings.md#outcome) | S |
| 260 | **Person-checked GraphRAG evaluation samples.** No person checked the 30 generated global questions or judged a sample of the Opus judgements, both of which §9 asks for. | [C22](specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24) | S |
| 261 | **GraphRAG evaluation on more sets.** §9 also names meeting transcripts and a DBpedia subset about one domain, and a text baseline that retrieves by vector search rather than BM25 over 20 documents. The effect of §7.3 on C18 and the refresh tokens per thousand changed facts remain unmeasured. | [C22](specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24) | M |
| 264 | **Explicit property order in the other model schemas.** Constrained decoding writes members in the order a schema lists them, and only the global map and reduce schemas name an order. The draft, report and ingest schemas reach providers sorted by name, and a measured run should decide whether a reasoning-first order helps them. | [C22](specs/C22-graph-rag-community-summaries.md#paid-acceptance-and-evaluation-2026-10-24) | S |
| 329 | **Node query and export controls.** Recheck the small-query process variation and the accepted 0.4% to 1.5% export costs of borrowed native term validation on a quiet Intel host. Keep complete term consumption and fresh-process pairing. | [P05](specs/P05-node-bindings.md#borrowed-native-term-validation), [Benchmarks](benchmarks/bindings/RESULTS.md#per-call-costs) | S |
| 806 | **Watches on the inferred hierarchy.** A subtree watch follows the asserted hierarchy only. Add a scope that follows the kept classification, so a class that a reasoner places in the subtree also matches. Low priority. | [U12](specs/U12-ontology-workbench/SPEC.md#watches) | S–M |
| 807 | **Watches under triple protections.** A watch is refused while triple protections limit what its owner reads, because History and the change feed do not support them. Match and list only the changes the owner's protections show once they do. Low priority. | [U12](specs/U12-ontology-workbench/SPEC.md#watches) | S–M |
| 808 | **Email of the owner's own commits.** A watch lists the owner's own commits in the web UI and leaves them out of email. Add a per-watch option that also sends them. Low priority. | [U12](specs/U12-ontology-workbench/SPEC.md#watches) | S |
| 821 | **More sources of a verified address for watches.** A watch's mail goes to a configured user's `email`, an OIDC `email` claim with `email_verified` or a trusted proxy header. Take the `email` of a Cloudflare Access assertion, and read UserInfo for `email` when the ID token leaves it out. Low priority. | [U12](specs/U12-ontology-workbench/SPEC.md#watches), [C21](specs/C21-outbound-notifications.md) | S |
| 949 | **Long shared prefixes in vocabulary lookups.** Two long keys that share a long prefix are still rebuilt to it for a short key later in their block. A checked lookup by key rebuilds every key before the probe. Decode an unwanted key only up to the least shared prefix before the next wanted key, give the lookup by key the unchecked suffix comparison, and measure both on the instruction screen. | [X11](specs/X11-index-compression-and-predicate-patterns.md#item-948-front-coded-lookups) | S |
| 1052 | **Candle's own thread pool within the embedding limits.** Candle 0.11 runs elementwise operations of 65,536 elements or more on a process-wide pool, which the server turns off with `CANDLE_NUM_THREADS=1` because its threads ignore a model's thread count, nice value and release hook. With the pool, all-MiniLM-L6-v2 embedded 119 documents per second on `atlas` against 90 without it. Size and prioritize that pool from the local provider's settings, or move the operations onto the embedding pool, and drop the `CANDLE_CPU_MASK` setting once Candle caches its thread count. | [F12](specs/F12-local-embeddings.md#outcome) | S |
| 1165 | **The logged status of a timed-out body that the client drops.** When a finite body's idle or transfer limit fires and the client drops the unread body before the timer has run the body's observation callback, the access log records status 499. When the callback runs first, it records the response's own status. The outcome is Timeout either way. Record the body end that the timer latched first, so that one cause gives one logged status. | [X05](specs/X05-streaming-query-execution.md#finite-http-body-limits) | S |
| 1328 | **Governed metrics and curated query routing.** Extend C16 stored queries in administrator configuration with a metric definition carrying a measure, unit, counting grain with fan-out refusal or allocation, allowed dimensions, aliases, review policy and optional F13 incremental-view backing. Route matching Ask and MCP requests deterministically to the approved definition and return the metric version and dataset commit beside the value. Follows the initial release. | [C16](specs/C16-stored-queries.md), [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md) | M |
| 1329 | **Hierarchical document trees and deterministic structural chunk context.** Model ingested documents as an RDF structural tree from document through sections, headings and passages or table cells with optional bounding-box and cell anchors. Prepend deterministic structural context, including the title, heading path, source date and linked entity labels, before BM25 and vector chunk indexing, and expose section-tree navigation in MCP alongside hybrid search. Follows the initial release. | [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md), [C25](specs/C25-evidence-and-assessments.md) | M |
| 1330 | **Closed-world OWL-to-SHACL write guards and static query satisfiability checks.** Compile OWL 2 domain, range, cardinality, functional and disjointness axioms into enforceable closed-world SHACL write guards alongside items 457 and 975. Extend `check_query`, `sparkles lint` and Ask repair to flag statically unsatisfiable SPARQL patterns, such as disjoint class intersections and domain or range contradictions, before execution. Follows the initial release. | [F21](specs/F21-ontology-api.md), [C10](specs/C10-write-time-validation.md), [C17](specs/C17-agent-memory.md) | M |
| 1331 | **Guarded stored updates as typed agent actions.** Extend item 39's stored updates with optional declarative ASK or SHACL preconditions and refusal messages, dry-run diff previews, head and definition-version pins, and optional staging to a review branch or item 462's approval queue. Keep external side-effect orchestration and imperative action scripts outside the database. Follows the initial release. | [C16](specs/C16-stored-queries.md), [C15](specs/C15-write-previews.md) | S–M |
| 1332 | **Agent memory ergonomics, coverage signals and compiled briefs.** Add compact coverage and review-state metadata to `link_entities` and item 488's `ask` tool without introducing a separate preflight gate. Add `ingest_episode` and bitemporal `entity_timeline` wrappers over C25 and C27, and extend C18 consolidation and C22 reports to maintain pre-compiled entity and topic briefs invalidated through `prov:used`. Follows the initial release. | [C17](specs/C17-agent-memory.md), [C25](specs/C25-evidence-and-assessments.md), [C27](specs/C27-valid-time-profiles.md) | M |
| 1333 | **Pre-parsed document and web-capture import contract.** Extend `POST /$/ingest/{ds}` and revision linking with a provider-neutral import contract that accepts pre-parsed layout trees, bounding-box or table-cell anchors, canonical URLs, capture timestamps, content digests and parser provenance from external extractors and crawlers, with changed-passage diff previews before claim review. Keep web crawling and browser rendering outside the database. Follows the initial release. | [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md), [C25](specs/C25-evidence-and-assessments.md) | S–M |
| 1334 | **Zero-copy projection export for external graph analytics.** Add an optional Arrow, Parquet or GraphAr export for permission-filtered, commit-pinned F14 graph projections with explicit direction, multiplicity, weight handling and node-identifier correspondence, together with an optional PostgreSQL or DuckDB/Arrow graph bridge so external SQL, CPU, GPU or ML libraries can run specialized analytics without embedding third-party runtimes in the server. Follows the initial release. | [F14](specs/F14-graph-algorithms.md) | S–M |
| 1730 | **Semantic conservativity gates for protected merges and change requests.** Add an optional conservativity check to protected branch merges and vocabulary change requests that compares entailed class hierarchies and assertions over the pre-change signature before applying an edit. Report every added or lost consequence over existing terms even when the structural diff adds or removes no named classes. Follows the initial release. | [F24](specs/F24-owl-classification/SPEC.md), [U12](specs/U12-ontology-workbench/SPEC.md) | M |
| 1731 | **Syntactic locality module extraction and entailment-preserving retrieval slices.** Extract bottom, top and star syntactic locality modules over a seed signature so a sub-ontology preserves every OWL 2 DL entailment over those terms. Use locality modules as an optional grounding strategy for GraphRAG and Ask, and add an offline entailment-preservation evaluation over retrieval slices rather than neighborhood coverage alone. Follows the initial release. | [F24](specs/F24-owl-classification/SPEC.md), [C18](specs/C18-natural-language-questions-and-ingest/SPEC.md) | M |
| 1732 | **Machine-checkable offline derivation certificates.** Export a compact, commit-pinned derivation bundle of asserted triples, rule-named derivation steps and an input digest that a minimal standalone verifier can recheck offline without trusting the server. Distinguish standard-profile derivations from user-supplied rule derivations in the verdict and reject forged or altered lines with the failing rule and line number. Follows the initial release. | [F24](specs/F24-owl-classification/SPEC.md), [C25](specs/C25-evidence-and-assessments.md) | M–L |
| 1733 | **Semantic certification and clash probing for SSSOM crosswalks.** Reason over each side of an SSSOM vocabulary mapping to flag unsupported match predicates, list unmapped parents and downgrade refuted exact matches without strengthening unproved claims. Add a clash probe that translates source axioms through the mapping into the target vocabulary and reports any resulting unsatisfiable classes or contradictions. Follows the initial release. | [F24](specs/F24-owl-classification/SPEC.md), [U12](specs/U12-ontology-workbench/SPEC.md) | M |
| 1734 | **First-order and SMT export with explicit coverage accounting.** Export OWL and RDF ontologies to TPTP and SMT-LIB while naming and counting every axiom the translator cannot represent, supporting external theorem provers and secondary differential testing alongside HermiT. Follows the initial release. | [F24](specs/F24-owl-classification/SPEC.md), [F21](specs/F21-ontology-api.md) | S–M |
| 1757 | **Write-source header OpenAPI schema (`F6`).** Document the `Sparkles-Write-Source` header and `503 write-backpressure` response in `sparkles-openapi` (malformed header validation with HTTP `400` before feed admission is already enforced in `sparkles-runtime`). | [X16](specs/X16-storage-consolidation/README.md) | S |
| 1758 | **Broken-branch MCP delete status without `sparkles:admin` (Wave G).** Return the `sparkles:admin` scope challenge rather than `503` when an MCP caller lacking `sparkles:admin` attempts to delete a broken branch. | [C11](specs/C11-mcp-server.md#outcome) | S |
| 1759 | **Standalone tool history resolution order (Wave G).** Check `Endpoint::Query` authorization before resolving historical snapshots in standalone tools (`find_paths` and `Tools::reader`). | [C33](specs/C33-agent-platform-controls/SPEC.md#outcome) | S |
| 1760 | **Shared view worker pool dataset concurrency (Wave G).** Avoid serializing independent datasets across maintenance rounds in `crates/sparkles-incremental/src/runtime/pool.rs:62`. | [F13](specs/F13-incremental-views-and-provenance.md#outcome) | S |
| 1761 | **Reasoner checkpoint early-refusal cleanup and `se:cacheLs` replay exclusion (Wave G).** Call `discard_records()` on early delta-buffer allocation refusal (`checkpoint.rs:227/230,256`) and explicitly exclude `se:cacheLs` during replay. | [F23](specs/F23-reasoner-core/SPEC.md#outcome) | S |
| 1762 | **Ontology frame justification cap, head scan budget alignment and TS fetch-report fields (`F4`/`F1`).** Lift or paginate the 256-axiom justification cap enforced server-side (`crates/sparkles/src/handles/ontology/classify/justify.rs:6`) and in the "Why?" UI button (`ui/src/lib/classification-read.ts:537`), align `head.rs`'s 100k scan budget with the 10k reified-declaration bound, and expose the remaining fetch-report return fields in TypeScript `admin.ts`. | [U12](specs/U12-ontology-workbench/SPEC.md#outcome), [F21](specs/F21-ontology-api.md#outcome) | S |
| 1763 | **Layered store predicate-object statistics and Ask `usage_scope` follow-ups (Wave G).** Fix `predicate_objects` overcounting on layered stores when `include_inferred = false` and a predicate exceeds 200k rows (`sparkles-schema/src/statistics.rs:101`), and include the layer inferred graph in assistant `usage_scope` on default-graph-only bases (`sparkles-assist/src/ask/graphs.rs:80-92`). | [F16](specs/F16-materialization-at-scale.md#outcome) | S |
| 1764 | **X17 tiered-segment server configuration, transfer scheduling, production S3 adapter, shared-flight cancellation and crash images (Wave G).** Wire server backend configuration and background transfer scheduling onto the delivered X17 library tiering layer, add a production S3 `SegmentBackend` adapter, cancel shared-flight cache fills when all waiters drop, and add process-crash image coverage across tier sync boundaries. | [X17](specs/X17-tiered-segments/SPEC.md#outcome) | M |
| 1765 | **Key-probe filtered target preflight and cancellation-mid-sample test (Wave G).** Add filtered target row-budget preflight in `PrefixScan::plan` (`keyprobe.rs:404-407`) and add a regression test covering cancellation mid-sample. | [X15](specs/X15-join-algorithms-and-estimation/SPEC.md#outcome) | S |

## Tier 6: later operational completion

Release artifacts, recovery, startup, audit and the adopted encryption workflows advance
in the parallel completion program above. These larger operational extensions retain
their explicit adoption, compatibility and failure-model decisions. Their later placement
does not waive a required phase or delay an independent accepted capability.

| # | Item | Spec | Size |
|---|---|---|---|
| 63 | **Authentication additions.** Require a supported deployment need and separate interoperability and failure fixtures for mutual TLS, OCSP, opaque-token introspection, front-channel logout and Cloudflare group lookup. | [C09](specs/C09-dataset-access-control.md#roadmap-follow-ups-2026-10-12) | M |
| 66 | **Replication (Phase 2a verification, Phases 2b and 3).** Finish R17 NixOS VM and R18/V7 Intel benchmark checks for Phase 2a, then add branch families, encrypted captures, archiving, lease-owned forward-only object-store publication, multiplexed peer SSE commit-frontier push, three-state replica liveness (`fresh`, `grace`, `shed`), opaque causal read-your-writes bookmarks, synchronous quorum and lease failover. | [F10 §13](specs/F10-replication.md#13-replication-and-high-availability-design), [gates](specs/F10-replication.md#138-verification-and-failure-injection-gates) | XL |

## Tier 7: compatibility leftovers

These were left out on purpose. They stay on the list and are reconsidered when users ask
for them.

| # | Item | Spec | Size |
|---|---|---|---|
| 69 | **ARQ extras on demand.** Require a client parity case per extension outside item 51. Candidates include JavaScript functions, `afn:context`, Leviathan, the `JSON` form, grouped `EXISTS { … }`, multi-argument `AGG`, printing in `afn:print` and `afn:execTime`, and locale collation. | [G06](specs/G06-arq-query-extensions.md#roadmap-follow-ups-2026-10-12) | M each |

## Completed

See the [changelog](../CHANGELOG.md#wave-e) for landed Wave E workstreams,
[Wave D](../CHANGELOG.md#wave-d) for completed Wave D workstreams,
[Pre-Wave D delivery checks](../CHANGELOG.md#pre-wave-d-delivery-checks) and
[earlier milestones](../CHANGELOG.md#replication-design-classification-and-query-execution)
for replication design, classification and query execution results. Recorded
extension evaluations live in the
[extension decision records](specs/EXTENSION-DECISIONS.md). Each
[specification](specs/README.md) records its implementation history under Outcome.

## Keeping this current

Update this document when an item ships, changes tier or gets a new spec. A new known gap
in a feature guide gets a roadmap item in the same commit. When an item ships, its spec's
Outcome records what landed, [FEATURES.md](FEATURES.md), the affected guide and the
relevant [benchmark report](benchmarks/README.md) change
in the same commit, and the Known gaps bullet drops the item's number. Remove
the row once its acceptance passes and record completion in CHANGELOG.md and the
spec Outcome. When part of an item ships, keep the row for its remaining scope.

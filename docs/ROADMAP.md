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

### Test the limits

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
`D2`–`D4` and `D6`–`D11`, covering control-log idle overhead, adaptive
compaction and cold-open checks, FastCDC backup upload measurements, reasoner
maintenance and derivation-record parity, incremental view write screens,
ontology scale and off-writer classification hold times, backup lock-hold
confirmations, unified executor timing and demand reasoning latency.
[Wave D workstreams](ROADMAP-DETAILS.md#wave-d-core-database-and-standards-completeness)

### Wave E. Competitive benchmarks and scale optimization

Storage and query scale work includes memory-mapped binary planner statistics
(`stats.bin`, Reader 17), opt-in Format 6 partitioned vocabularies (Reader 15),
`bp128-columns` (Reader 18), Format 6 virtual GSPO `default-gspo-v1` (Reader
19), Unix-only opt-in Format 7 LSM runs and single-copy delta `delta-runs-v1`
(Reader 20), and library-level tiered hot/cold segments (Reader 16) with lazy
open and idle unload.

Remaining Wave E exit work consists of quiet Intel timing confirmations across
`E1` (`700`, `996`, `40`, `88`, `91`, `1246`, `600`, `448`, `170` and core
benchmark cells), `E5` (`1472`), `E9` (`1605`, `1690`, `1621`, `736`), `E11`
(`1490`, `847`, `1097` and Format 6 timing gates) and `E12` (X15 query screens
including large predicates and short WatDiv `F`/`C` queries).
[Wave E workstreams and targets](ROADMAP-DETAILS.md#wave-e-competitive-benchmarks-and-scale-optimization)

### Wave F. Bindings parity, web UI and operational completion

Remaining Wave F work closes narrow F1 and F2 follow-ups (worker and CLI
analysis handles, CLI and C gate controls, sorted batch probe timing, Phase 1
mapping gaps, cross-server clone cancellation and qualification, Node.js
`DESCRIBE` callbacks and parallel `LATERAL` measurements, remaining write
previews and in-memory clone validation and stored queries), verifies hosted
package and server publications including the `windows-storage` CI job (58,
59), completes post-publication compatibility checks (60), reruns multi-dataset
recovery and Demos 2.1 and 2.4 against installed releases (F8), runs quiet
Intel startup and ontology preview checks (657, 707, 736, Cell 12) and
refreshes published benchmark tables after final quiet Intel runs finish. The
[Workbench](visualization/ontology-workbench.md#ontology-review) covers
single-branch ontology review alongside ranked entity search, branch write
grants and paged thesaurus trees.
[Wave F workstreams and release checks](ROADMAP-DETAILS.md#wave-f-bindings-parity-web-ui-and-operational-completion)

### Pre-0.1.0 expanded release queue

Before tagging 0.1.0, Sparkles completes six additional release streams
combining newly scoped operational work with items promoted from later tiers.

- **Named storage formats and default switch:** expose named index formats
  (`flat`, `partitioned` and `lsm`) while preserving backward-compatible reads
  and explicit overrides. Promote the partitioned format (Format 6) to the
  universal default after admitting budgeted partial compaction for partitioned
  generations and quiet Intel timing confirmations (14, 1490, 847 and 1097)
  under item 1772, with Format 7 LSM promotion blockers tracked under item
  1780.
- **Progress, ETA and live observability:** add bulk-load progress, ETA and
  per-file multi-bar reporting across core, the `/$/tasks` endpoint, CLI
  standard error in normal and quiet mode, and the Web UI (1773). Expose live
  in-flight query telemetry alongside `sparkles running` and `sparkles tasks`
  CLI subcommands (1774). Unify progress, ETA and quiet-mode bars across
  indexing, compaction, reasoning, OWL classification, backup, snapshot, clone,
  dump, graph algorithms and view builds (1775).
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
- **Operational completeness and polish:** close narrow operational fixes
  (1758, 1759, 1760, 1761, 1765, 1165) and browser E2E CI coverage (1158),
  preserve job records across clones (936) and expose branch and component rank
  detail for citations (1770). Ship asynchronous graph views (420),
  multi-threaded RDF/XML loading (669), typed `sparkles-client` admin routes
  with opt-in proactive rate-limit pacing from the `RateLimit` header (47), and
  SPARQL/ARQ completeness for grouped `EXISTS`, shortest property paths and
  streaming `SERVICE SILENT` and loop federation (1777).
- **Product, AI, ontology and web workbench:** ship live query profiling and
  verified rewrites (27), guarded stored updates (1331), governed metrics
  (1328), OWL-to-SHACL write guards (1330), agent memory ergonomics and
  compiled briefs (1332), semantic conservativity gates (1730), syntactic
  locality modules (1731), zero-copy projection export (1334) and watch
  extensions (806, 807, 808, 821). Close Web Workbench gaps covering the
  GraphQL Playground UI, reasoning-aware Ask and facets, Mappings UI, schema
  diagram validation overlays, Leiden embedding-map coloring and
  restricted-caller projections (1778, 233, 120, 140, 142).
- **Security, authentication and tiered operations:** deliver a default TLS 1.3
  profile preferring hybrid post-quantum key exchange (X25519MLKEM768 and
  SecP384r1MLKEM1024) with AES-256-GCM, SHA-384+ and non-deprecated classical
  interoperability fallbacks, plus a selectable strict CNSA 2.0 profile using
  pure ML-KEM-1024 key establishment and ML-DSA-87 signatures, with no
  NSA-deprecated defaults or recommendations. Add native CAC, PIV and YubiKey
  X.509 principal mapping, policy OID and EKU enforcement, CRL revocation and
  opt-in CLI PKCS#11 URI support (63). Ship hybrid post-quantum, full
  post-quantum and classical encryption with CNSA 2.0-aligned defaults (65),
  and wire X17 tiered-segment server configuration, transfer scheduling and S3
  storage integration (1764).

[Pre-0.1.0 expanded release queue](ROADMAP-DETAILS.md#pre-010-expanded-release-queue)

### Wave G. Evidence-gated breadth and distributed operation

High-effort breadth, multi-quarter engine rewrites and long-tail optimizations
stay deferred until post-0.1.0 workloads demonstrate demand. Wave G retains
deferred work across replication and two-way Git remotes, virtual graphs,
fragment composition, commit-time views, full native OWL 2 DL tableau search
and outlier tuning, desktop and heavy UI expansion, multimodal and local model
runtimes, additional query languages, extra comparators and demos, and
post-merge optimization backlogs, alongside the remaining deferred tail phases
of narrowed v1 umbrellas.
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

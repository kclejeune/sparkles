# Roadmap

A museum has two records for an artist. If a curator links them, which works
will gain a new attribution? What will change in the public catalog? If the
curator later discovers a mistake, can someone still explain why yesterday’s
catalog gave a different answer?

Graphs and ontologies make those questions expressible, yet answering them
often means copying data between an ontology editor, a database and application
code, then reconstructing which version each tool saw. Sparkles brings modeling,
reasoning and querying onto one versioned graph.

Fast reasoning and query execution keep consequence checks inside the editing
loop. A curator can see what an edit implies before accepting it, even as a
collection grows.

The [feature guide](FEATURES.md) explains what works today. Looking for a
numbered item or an older bookmark? The [engineering index](ROADMAP-DETAILS.md#contents)
lists the active sections. Active section links work with `ROADMAP-DETAILS.md`
in place of `ROADMAP.md`, while archived delivery-step sections live in the
[changelog](../CHANGELOG.md#pre-wave-d-delivery-checks).

[What comes first](#delivery-checks) · [What follows](#delivery-priorities) · [Engineering reference](#engineering-reference)

## Delivery checks

Remaining v1 checks focus on quiet Intel measurement gates across Waves D and E
and release verification on hosted runners. Archived delivery history lives in
the [changelog](../CHANGELOG.md) and in the affected
[specification outcomes](specs/README.md), while extension evaluations live in
the [extension decision records](specs/EXTENSION-DECISIONS.md). Verified
improvements ship as they are ready.

### Test the limits

Scale measurement guidance for join planning (`454`) and bounded exchange
(`857`) remains in [Test the limits](ROADMAP-DETAILS.md#test-the-limits), with
completed scale measurements recorded in the [benchmark reports](BENCHMARKS.md).

## Delivery priorities

Remaining v1 exit work covers quiet Intel timing confirmations across Waves D,
E and `F4`/`F8`, hosted package and server publication (`58`, `59`),
post-publication API compatibility checks (`60`), installed-artifact recovery
and full Demo 2.4 (`452`), and narrow `F1` and `F2` follow-ups. Earlier checks
carry their evidence forward so release verification tests only open gaps.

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

Remaining Wave F work closes narrow `F1` and `F2` follow-ups (worker and CLI
analysis handles, CLI and C gate controls, Rust callback panic containment,
sorted batch probes, Graphalytics harness and `algo:` editor completion,
streaming `SERVICE` and mapping gaps, cross-server clone cancellation and
qualification, ARQ foreign `DESCRIBE` callbacks and parallel `LATERAL`
qualification, remaining write previews and in-memory clone validation and
stored queries), verifies hosted package and server publications including the
`windows-storage` CI job (`58`, `59`), completes post-publication compatibility
checks (`60`), reruns multi-dataset recovery and Demos 2.1 and 2.4 against
installed releases (`F8`), runs quiet Intel startup and ontology preview checks
(`657`, `707`, `736`, Cell 12) and refreshes published benchmark tables after
final Forge runs finish. The
[Workbench](visualization/ontology-workbench.md#ontology-review) covers
single-branch ontology review alongside ranked entity search, branch write
grants and paged thesaurus trees.
[Wave F workstreams and release checks](ROADMAP-DETAILS.md#wave-f-bindings-parity-web-ui-and-operational-completion)

### Wave G. Evidence-gated breadth and distributed operation

Defer high-effort breadth, multi-quarter engine rewrites and long-tail
optimizations until v1 workloads demonstrate demand. Wave G retains deferred
work across replication and two-way Git remotes, virtual graphs, fragment
composition, commit-time views, full native OWL 2 DL
tableau search and outlier tuning, desktop and heavy UI expansion, multimodal
and local model runtimes, additional query languages, extra comparators and
demos, and post-merge optimization backlogs, alongside the deferred tail phases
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

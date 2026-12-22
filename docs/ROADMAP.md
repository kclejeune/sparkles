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

Pre-Wave D delivery checks are complete, and the Wave D core database and
standards batches have landed while 24 remaining Wave D measurement gates stay open
alongside the Wave E quiet Intel timing confirmations. Completed checks and
landed waves are archived in the
[changelog](../CHANGELOG.md#wave-d) and in the affected
[specification outcomes](specs/README.md), and extension evaluations live in the
[extension decision records](specs/EXTENSION-DECISIONS.md). Verified
improvements ship as they are ready.

### Test the limits

Pre-Wave D scale checks are complete, with the quiet `forge` single-binary
matrix and matched two-revision query gate, the quiet `atlas` write churn
screen, spilled `ORDER BY` qualification, the three-pair `1193` and `1754`
bisect and the closed directed-closure check archived in the
[changelog](../CHANGELOG.md#test-the-limits) and the
[benchmark reports](BENCHMARKS.md). The preserved measurement guidance for join planning (454) and bounded exchange
(857) stays in [Test the limits](ROADMAP-DETAILS.md#test-the-limits).

## Delivery priorities

Wave D core batches, all twelve Wave E implementation workstreams, Wave F
implementation workstreams (`F1` through `F7` source/workflow work, `F8`
functional replay and `F9` screenshot capture), pre-v1 simplification cleanups
and the first query performance recovery have landed. Remaining v1 exit work
covers quiet Intel timing confirmations across Waves D, E and `F4`/`F8`,
hosted package and server publication (`58`, `59`), post-publication API checks
(`60`), installed-artifact recovery and full Demo 2.4 (`452`), and narrow `F1`
and `F2` follow-ups. When an earlier check already proves a requirement, carry
that evidence forward and test only the gaps.

### Wave D. Core database and standards completeness

Core Wave D batches have landed, delivering C25 evidence closure, C27
valid-time projections and assessment expiry, C26 durable jobs scale and Git lease fencing, F05
backup hardening and Object Lock recovery commands, F23 stratified maintenance
and columnar derivation records, F13 live-query caps and snapshot containment,
F21/F24 OWL read and classification budgets, F18 supported-inference
protections and F22 maintained analyses over C26. D10 unified collected and
streamed execution (`453`), charged merge spill writers (`1144`, `1192`),
updated conditional merge and `EXISTS` key-set admission (`854`, `1197`) and
balanced wide joins beyond subject stars (`84`). Twenty-four measurement gates
remain open across `D2`–`D4` and `D6`–`D11` for the combined Wave D and E quiet
Intel benchmark sweep.
[Wave D workstreams](ROADMAP-DETAILS.md#wave-d-core-database-and-standards-completeness)

### Wave E. Competitive benchmarks and scale optimization

All twelve implementation workstreams (`E1` through `E12`) have landed:
memory-mapped binary planner statistics (`stats.bin`, Reader 17) and small-write
feed hardening (`E1` Part 1), BM25F multi-field search, CJK/Thai/Fuseki
analyzers, vector quantization and caching, GeoSPARQL datum grids and
partial-grant disclosure (`E2`), Ask grounding, prompt-cache billing, GraphRAG
global routing and MCP admin scope challenges (`E3`), C33 shape templates,
composite agent tools, memory parity and Demo 2.1 replay (`E4`), C30 resource
catalog resumable downloads, persistent manifests (Reader 14) and discovery
licence gates (`E5`), C31 merge requests, preview verdicts, lint checks and
gate suites (`E6`), F13 WebSocket live queries, parallel passes, branch and
inferred views and provenance (`E7`), maintained SHACL-AF/SPIN rules, recursive
incremental SHACL and F13 demand table maintenance (`E8`), persisted OWL
property and individual entailments, frame justifications, `imports=fetch`,
narrower head fallbacks, cold OWL mapping and Individuals paging (`E9` Part 1),
F16 separate derived-fact layers and canonical `owl:sameAs` representatives
(`E10`), X16 Format 6 (Reader 15), partial compaction, X17 library-level tiered
hot/cold segments (Reader 16) and lazy open with idle unload (`E11`), and X15
characteristic pairs, bounded key-probing, degree caps and factorized join
estimation (`E12`).

Remaining Wave E exit work consists of quiet Intel timing confirmations across
`E1` Part 2 (`700`, `996`, `40`, `88`, `91`, `1246`, `600`, `448`, `170` and
core benchmark cells), `E5` (`1472`), `E9` Part 2 (`1605`, `1690`, `1621`,
`736`), `E11` (`1490`, `847`, `1097` and Format 6 timing gates) and `E12` (X15
query screens including large predicates and short WatDiv `F`/`C` queries).
[Wave E workstreams and targets](ROADMAP-DETAILS.md#wave-e-competitive-benchmarks-and-scale-optimization)

### Wave F. Bindings parity, web UI and operational completion

Wave F implementation across bindings, MCP, server endpoints, Workbench and Web
UI controls, container headroom, v1 API compatibility, release workflows,
functional recovery replay and pinned UI screenshots has landed. Remaining v1
exit work publishes candidate packages and server images on hosted runners
(`58`, `59`), reruns multi-dataset recovery and Demos 2.1 and 2.4 against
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

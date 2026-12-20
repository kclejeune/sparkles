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

All Pre-Wave D delivery checks are complete, and Wave D is the next active
priority. Completed checks are archived in the
[changelog](../CHANGELOG.md#pre-wave-d-delivery-checks) and in the affected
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

With the Pre-Wave D delivery checks complete, the following waves cover the
remaining work. When an earlier check already proves a requirement, carry that
evidence forward and test only the gaps.

### Wave D. Core database and standards completeness

Make a revision mean the same thing across queries, search, inference and
history across the remaining workstreams (`D1`–`D4`, `D6`–`D11`). Finish
valid-time UI, expiry integration and binding parity, control-log idle
verification, adaptive compaction, Object Lock CLI recovery, the backup
chunking and codec measurement gate, and the remaining unified executor
mode-removal and Intel timing gates. Complete external performance confirmation
for the shared reasoner maintenance core, derivation records, incremental view
change-ring commits, ontology scale budgets, off-writer classification timing,
C25 evidence read-contract `reviewedOnly` visibility, witness accounting and
quiet-host test and write-screen qualifications.
[Wave D workstreams](ROADMAP-DETAILS.md#wave-d-core-database-and-standards-completeness)

### Wave E. Competitive benchmarks and scale optimization

Qualify the integrated engine under sustained reads and writes across twelve
workstreams (`E1` through `E12`). Replace JSON planner statistics with a
versioned memory-mapped binary format, run the core benchmark cells and verify
authorized hybrid search against the best matches the caller may see. Deliver
the agent memory reference workflow (Demo 2.1), resource catalog licence gates,
merge requests and gate suites, asynchronous graph, branch and inferred views,
maintained SHACL rules, default-route classification confirmations, the derived
materialization layer with canonical `owl:sameAs` representatives, serial WAL
latency recovery ahead of partitioned vocabularies and tiered hot/cold storage
segments for 1B–100B+ scale (`E11`) and factorized join estimation (`E12`).
[Wave E workstreams and targets](ROADMAP-DETAILS.md#wave-e-competitive-benchmarks-and-scale-optimization)

### Wave F. Bindings parity, web UI and operational completion

Verify the packages and server images that deployments install across nine
workstreams (`F1` through `F9`). Close language-binding and MCP parity,
Graphalytics, SERVICE, Fuseki, history and mapping gaps, streaming Git sync,
Ontology and Thesaurus Workbench workflows, web UI views, jobs and gates,
container memory headroom and v1 API compatibility checks. Publish candidate
packages and images, restore multiple datasets with branches, pinned evidence,
paused jobs, search indexes and changed permissions alongside Demos 2.1 and 2.4
and embedded startup checks, then finalize the release documentation.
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

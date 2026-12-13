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
lists the original sections. Existing section links work with
`ROADMAP-DETAILS.md` in place of `ROADMAP.md`.

[What comes first](#delivery-checks) · [What follows](#delivery-priorities) · [Engineering reference](#engineering-reference)

## Delivery checks

These delivery checks come before any remaining work in Waves D, E or F.
Verified improvements ship as they are ready. Work on the guides, interface
and client libraries can proceed alongside engine fixes wherever the behavior
they depend on is stable.

### Finish the current changes

Start with the moments when someone has to trust what’s on screen. Moving
through history should keep the selected revision and the displayed rows
together. Explaining another query must leave the original download intact.
A repair previewed on a draft must never reach the published collection by
accident.

The [first set of checks](ROADMAP-DETAILS.md#finish-the-current-changes)
also covers large imports, inference and how much memory a query can use.
The [museum tutorial](examples/museum/README.md) walks through the attribution
from the command line. The next step is to carry that same example into
Workbench and the client guides, with a result readers can check at each step.

### Protect reads and writes

A colleague might update the draft while the curator is reviewing it.
Sparkles should detect the change at the moment of writing and ask for a
fresh review. The same protection should apply from a script. A saved query
that someone replaces with an update must never turn a read into a write.

[Read and write checks](ROADMAP-DETAILS.md#protect-reads-and-writes) cover
concurrent edits, changes in access, interrupted requests and recovery.

### Complete the workflows

| Who | What a complete workflow looks like |
|---|---|
| Ontology curator | Try the identity link on a branch, inspect the new inferences, resolve a validation failure and publish the reviewed change. |
| Application developer | Run the catalog query locally and against a server. Test which rows changed and subscribe to later corrections. |
| Developer building AI memory | Retrieve a claim with its source, correct it and replay what the application knew when it answered. |
| Operator | Restore the collection, verify access and tell which queries are ready while indexes recover. |

The [workflow checks](ROADMAP-DETAILS.md#complete-the-workflows) cover the
whole task, including how to recover when something goes wrong. The same
terms, defaults and errors should make sense in the Workbench, command line
and language bindings.

### Test the limits

The planned [scale tests](ROADMAP-DETAILS.md#test-the-limits) will measure
time to first useful answer, memory per edit and query responsiveness during
bulk import. Each test should check answers against a reference. The
[benchmark reports](BENCHMARKS.md) should identify comparable workloads
and explain how to reproduce each measurement.

### Decide which extensions to pursue

One proposal would let a developer find the first revision that changed an
answer, even if a later edit reversed the change. Another would let a reviewer
test a proposed merge against the answers an application relies on.

For each [proposal](ROADMAP-DETAILS.md#decide-which-extensions-to-pursue),
compare a prototype with the simplest existing way to do the job. Record what
the evidence supports, including when to stop or revisit an idea. This step
ends when each proposal has a decision.

## Delivery priorities

Once the five steps are complete, the following waves cover the remaining
work. When an earlier check already proves a requirement, carry that evidence
forward and test only the gaps.

### Wave D. Core database and standards completeness

Make a revision mean the same thing across queries, search, inference and
history. Check that an incremental edit produces the same conclusions as a
fresh calculation and that an explanation traces them to the right facts.
Establish repeatable baselines for writes, backup and recovery.
[Wave D requirements](ROADMAP-DETAILS.md#wave-d-core-database-and-standards-completeness)

### Wave E. Competitive benchmarks and scale optimization

Run those workloads under sustained reads and writes. Compare search results
with the best matches the reader is allowed to see. Exercise a memory
application from the first accepted claim through correction and withdrawal,
checking citations through the command line and language clients.
[Wave E workloads and targets](ROADMAP-DETAILS.md#wave-e-competitive-benchmarks-and-scale-optimization)

### Wave F. Bindings parity, web UI and operational completion

Verify the packages people actually install. Run the same workflows across
supported clients, then restore several datasets with branches, paused jobs
and changed permissions. Measure how long it takes to resume correct reads
and writes.
[Wave F release checks](ROADMAP-DETAILS.md#wave-f-bindings-parity-web-ui-and-operational-completion)

### Wave G. Evidence-gated breadth and distributed operation

Use the workloads above to decide where a distributed deployment, additional
graph models or stronger ontology checks would solve a demonstrated problem.
[Wave G decisions](ROADMAP-DETAILS.md#wave-g-evidence-gated-breadth-and-distributed-operation)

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

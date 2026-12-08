---
description: Methodology for OWL 2 EL and DL classification benchmarks measuring taxonomy agreement, coverage, runtime and memory against ELK and peer reasoners.
---

# OWL 2 EL and native DL classification

The [results](RESULTS.md) report taxonomy agreement, coverage, time and memory.
GO, ChEBI lite and the ORE 2015 EL sample support the EL comparison with ELK.
The ORE 2015 DL development, held-out and final splits and generated differential
suites measure distinct native DL fragments, bounded attempts and reference
agreement. HermiT and Konclude have their own syntax, consistency and completeness
contracts. The [run catalog](RUNS.json) indexes retained evidence, and the
[classification spec](../../specs/F24-owl-classification/SPEC.md#outcome) and
[reasoning guide](../../reasoning/owl-classification.md#owl-2-classification) document supported rules.

## Incremental edits and restart

The `incremental_classify` example compares a kept run after seeded removals and
returns with fresh classification. Compare the taxonomy, excluded axioms and
fallback status for each edit before timing. Use matched compiler and release
profiles and record thread count, rule expansion, resource limits, assertion scope
and default or EL-only mode. Record whether each arm starts a fresh process or
uses an already-open store. See the [incremental DL results](RESULTS.md#incremental-native-dl-classification)
and the [EL index and assertion edit results](RESULTS.md#incremental-el-index-and-assertion-edits-item-1365).

The [kept assertion comparison](RESULTS.md#kept-classification-with-assertions)
measures reuse when assertions change. The [restart comparison](RESULTS.md#kept-classification-reload-after-a-restart)
reports three measurements. A cold `classify()` opens the ontology and builds
a new taxonomy. A first `classify()` with a compatible sidecar after reopening
also opens the ontology, then reuses the reloaded taxonomy. The harness requires
`reused = true` for that arm. A dedicated kept read after a separate reopen
verifies and decodes the sidecar without opening the ontology. Dataset reopen
and initial file parsing are outside these call timings.

## What is measured

The harness is the example `crates/sparkles-owl/examples/el_classify.rs`, built with
`mbx build --release -p sparkles-owl --example el_classify`, with the server's mimalloc
allocator. It reads an ontology file, classifies it `--repeat` times in one process and
prints one JSON line. Each classification is a fresh `Saturation` that reads the axioms
in place, as the server's does from an open ontology, and `--owned` gives them instead
to a `Classifier` that keeps its own copy. The line gives the counts of axioms, classes, nodes and unsatisfiable classes, the
axioms outside OWL 2 EL and those used in part, the wall time of each classification, the
median, the times of indexing, saturation and the taxonomy in the last run, the number of
attempted conclusion applications, including duplicate messages, the classifier's own
memory estimate and its peak, and the peak resident
memory of the process after reading and at the end. `--heap` also counts the bytes that
the last classification held at once beyond the axioms read, which slows the run and
checks the estimate. `--taxonomy FILE` writes the direct taxonomy as
sorted `EQ` and `SUB` lines, so that two runs or two reasoners can be compared.
Use `--el-only` for an ELK comparison. The example accepts `--expansion cautious`
or `--expansion eager` and keeps `--eager` as an alias. Set `--max-memory BYTES`
for memory and `--dl-work` for the counting and rooted work limit. Unrooted attempts
have their own `--dl-attempt-work` and `--dl-attempt-width` limits.

A classification time starts with the axioms in memory and ends with the taxonomy built.
It includes the collection of the axioms' references, normalization and indexing,
saturation and the transitive reduction, and it excludes reading the file. The peak resident memory includes the axioms read, which the
caller holds in any case, and so it is an upper bound for the classifier.

The EL benchmark inputs are functional-style files that `el_classify --ofn-out` wrote from each
release's RDF/XML file, with the annotation assertions left out. The classifier ignores
annotations, so both reasoners read the same logical axioms from a smaller file. The
records give each file's SHA-256.

The [universal holder census](RESULTS.md#universal-holder-lookup-on-ore-2015-dl-development-files)
counts processed holder keys on ordinary successor edges in the disjunctive
classifier. It uses only ORE 2015 DL development files. A separate series runs
fresh release processes in interleaved orders and compares their classification
time, taxonomy hashes, completion status and work counters.

The [counting data-attempt comparison](RESULTS.md#data-attempts-in-counting-classification)
runs release `el_classify` binaries on a Boat worker across the ORE 2015 DL
development files and the Kepler16b probes. Named comparisons interleave base and
candidate arms per input and mode (`nocount`, `count`, `nocount-rooted` and
`count-rooted`) on one thread with three classifications per process. Whole-corpus
parity sweeps interleave the same builds on four threads with one classification per
process across all 206 parsable development files. HermiT 1.4.5.519 checks
consistency, unsatisfiable classes and named-class subsumptions on every newly
complete answer. Boat timings are approximate development measurements rather than
benchmark-host numbers.

An end-to-end time is the wall time of one `sparkles ontology classify FILE --format ofn`
process from its start to its exit, with the taxonomy written to a file, and its peak
resident memory is the process's. It includes reading the file, the selection of the
terminology, the classification and the output. A file classification compares two
builds in interleaved rounds that alternate which build runs first, through
`timed.py`, which records the wall time, the peak resident set and the exit status of
each process. The record keeps the outputs' comparison, which must find them byte for
byte equal.
A file classification reads the file's assertions with its terminology by default, and the
GO and ChEBI files hold none with logical content, so their runs read the same axioms with
or without `--no-assertions`. A comparison of the terminology alone on a file with
assertions passes `--no-assertions` to both builds.

## The reference reasoners

`scripts/elk-compare/elk.sh` runs the reference reasoners that `nix/reasoners` packages
from checksum-pinned releases. The flake builds them as `.#elk`, `.#hermit`, `.#whelk`,
`.#konclude` and `.#robot`. ELK 0.6.0 and HermiT 1.4.5.519 run on OWL API 5.1.20, and
Whelk 1.2.1 runs on OWL API 4.5.22 and Scala 2.13. Their jars come from Maven Central
and are checked against the SHA-256 sums of `nix/reasoners/elk.tsv`, `hermit.tsv` and
`whelk.tsv`. Konclude 0.7.0-1138 is the project's Linux x86_64 release binary, which links
Qt statically and is patched for Nix's C libraries, and it exists only on x86_64 Linux. ROBOT 1.9.11 is its release jar, which
bundles OWL API 4.5.29, ELK 0.6.0 and HermiT. Each Java package has a wrapper that names
nixpkgs' JDK 17, so a systemd unit with a minimal PATH runs it as it is.
`elk.sh path NAME` builds a package and prints its executable, and `ELK_CLASSIFY`,
`HERMIT_CLASSIFY`, `WHELK_CLASSIFY`, `KONCLUDE` and `ROBOT` name an executable built
elsewhere for a host that runs no Nix build.

`elk.sh run --reasoner elk|hermit|whelk|konclude` classifies a file. A JVM gets the heap
of `ELK_HEAP` as both `-Xms` and `-Xmx` and the G1 collector, and every reasoner runs in
a memory-capped systemd scope. The Java reasoners run
`scripts/elk-compare/ElkClassify.java`, which each package compiles against its own jars.
It reads the same functional-style file as `el_classify`, refuses a file with imports,
and repeats a load and a classification `--repeat` times in one JVM. Each run loads the
file with a fresh OWL API manager, creates the reasoner, with `--threads` workers for
ELK, and precomputes the class hierarchy. HermiT and Whelk classify on one thread. The
JSON line it prints gives the load time and the classification time of every run, the
live heap after a full collection with the reasoner still open, the peak resident memory
of the process and the JVM's arguments.

`--taxonomy` writes the reasoner's direct hierarchy in the functional-style form that
`scripts/el-oracle.py` reads, with the unsatisfiable classes in the node of
`owl:Nothing`. ELK stops at an inconsistent ontology, and the harness then writes one
node of every class, as the classifier does.

Konclude runs through `scripts/elk-compare/konclude.py`, one process per classification
with `-w` set to `--threads`. Its JSON line gives each process's wall time, which covers
the parse, the classification and the written hierarchy, the parse and total times that
Konclude's log reports and each process's peak resident memory. The script converts
Konclude's class hierarchy into the form above. It groups the classes by the cycles of
the subclass graph, since Konclude can write an equivalence as two subclass axioms, a
class equivalent to `owl:Thing` as `SubClassOf(owl:Thing A)` and an inconsistent
ontology as `SubClassOf(owl:Thing owl:Nothing)`.

HermiT and Konclude are complete OWL 2 DL reasoners, so they check the entailments that an
EL reasoner may miss on ontologies with individuals. Whelk is a second OWL 2 EL reasoner,
and ROBOT is the OWL API tool that OBO release pipelines classify with.

## Correctness evidence

The [rooted at-most comparison](RESULTS.md#rooted-at-most-agreement) ran the base and
repaired builds of `el_classify` on generated ontologies with both expansion strategies.
The historical invocation recorded in [RUNS.json](RUNS.json) used
`el_classify --rooted --counting`. The comparison checked the transitive closure of each
complete named taxonomy with HermiT, including equivalent and unsatisfiable classes and
the consistency of the ontology. It recorded parse failures and answers outside the work
bound separately. Ratios of derived conclusions pair the same input, thread count and
strategy on the two builds and include configurations that finished on both.

The property tests in `crates/sparkles-owl/tests/integration/classify.rs` compare the classifier with
an independent naive implementation of the EL++ completion rules on random ontologies,
and compare incremental runs with full runs after random additions and removals.

The Gene Ontology's release pipeline classifies the editors' file with ELK and writes the
direct inferred hierarchy back as asserted subclass axioms. The classifier's direct
hierarchy of the release is therefore compared with those asserted axioms.
`scripts/el-oracle.py --asserted ONTOLOGY.ofn TAXONOMY` counts the asserted subsumptions
between named classes that the taxonomy does not entail and the direct edges of the
taxonomy that are not asserted. Both are zero when the asserted hierarchy is exactly the
classifier's direct hierarchy, up to equivalent classes. The same check runs on ChEBI,
whose asserted hierarchy also holds some redundant edges.

Without its `--asserted` flag the script compares a taxonomy with ELK's, written by the
harness above or by ELK's command line with `-c -o FILE`. It reduces both to the same
partition of the classes into nodes and the direct edges between the nodes, and counts
the classes either side names alone, the classes whose nodes differ, the differences in
unsatisfiable classes and the missing and extra edges. The comparison covers GO, ChEBI
lite and all 298 ontologies of the ORE 2015 EL classification sample.

## Reproducing a run

Download the GO release `go.owl` and the ChEBI release `chebi_lite.owl`, write their
functional-style forms with `el_classify --ofn-out FILE INPUT`, and run
`el_classify --threads N --repeat 5 --taxonomy OUT INPUT.ofn` for each thread count on a
quiet host. For ELK, run `ELK_HEAP=4g scripts/elk-compare/elk.sh run --threads N
--repeat 5 --taxonomy OUT.ofn INPUT.ofn`, and compare the two taxonomies with
`scripts/el-oracle.py OUT.ofn OURS.txt`. Each record's `run.sh.txt` is the exact script.
A run that leaves axioms out, such as one with `--el-only`, also decides which classes keep
their complete answer, and its `classifyMs` includes that pass, which `coverageMs` reports.
`--no-coverage` turns the pass off for a comparison with ELK, which has no such pass. A run
that leaves nothing out takes no pass.
The ORE 2015 sample is `ore2015_sample.zip` of the ORE 2015 Reasoner Competition
Corpus, Zenodo record 18578. The 298 ontologies that
`pool_sample/el/classification/fileorder.txt` lists are functional-style files under
`pool_sample/files`, which both tools read as they are.

## Consistency and realization runs

`scripts/elk-compare/ore-dl.py scan` accepts `--task classification`, `--task consistency`
and `--task realization` (mapping to the corpus `instantiation` track). It derives one
deterministic split assignment from the shared inventory across tasks, preserving the
classification split, and projects each task onto that assignment so task membership
differences do not shift the development, held-out and final boundaries.

`el_classify` accepts `--task consistency` and `--task realization`. Under `--task consistency`
it writes the consistency verdict in its JSON line on standard output and optionally to
`--output FILE`; under `--task realization` it writes the canonical realization output to
`--realization FILE` (or `--output FILE`).
`scripts/elk-compare/konclude.py`, `scripts/elk-compare/ElkClassify.java` and
`scripts/elk-compare/elk.sh` accept `--task consistency` with `--output FILE` for consistency
verdicts and `--task realization` with `--realization FILE` (or `--output FILE`) for realization
outputs.

`scripts/elk-compare/dl-oracle.py` checks consistency and realization equivalence directly
between two reasoners, and `scripts/elk-compare/ours-compare.py --task` judges Sparkles
consistency and realization runs against HermiT or Konclude under the `equal`, `equal-common`,
`differs`, `sound` and `unsound` outcomes, enforcing exact named-individual signature agreement
when `--strict` is set. `scripts/elk-compare/ore-dl-bench.py` runs interleaved native Sparkles
and Konclude timing rounds with aligned per-round output writing (running Konclude canonical
conversion outside the timed window), optionally runs HermiT once beforehand (or reads a
recorded `--hermit-dir`) as a reference oracle outside the interleaved timing loop, binds
round-one verdicts to `runId`, and summarizes aligned outer wall ratios for accepted, complete,
judged-equal pairs alongside per-engine inner diagnostics and rejected rows in JSONL and
Markdown.

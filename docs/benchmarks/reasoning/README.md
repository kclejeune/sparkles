---
description: Methodology for LUBM query benchmarks over materialized closures and the cost of computing closures.
---

# LUBM and reasoning

The LUBM(100) query comparison loads the same precomputed OWL 2 RL closure
of 24,312,703 triples into five engines. The timer covers the HTTP query and
response after loading. All five engines agree on all 14 query answers. Most means use
ten requests after two warm-ups. The paired Sparkles and QLever `q2` means
use 60 samples across both engine orders and the same closure checksum.

[Materialization](RESULTS.md#lubm100) measures the work of deriving triples.
Its time is outside the query measurements. A count of newly derived triples
excludes the asserted data in the query input.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#lubm)

The reasoning gate of the [rewrite gates](../../BENCHMARKING.md#rewrite-gates) records its baseline in [the results](RESULTS.md#query-time-reasoning-latency). A change to the reasoner's query path, derivation on demand or RDFS on read runs `mise run bench:reasoning-latency` on forge and compares the record with that baseline through `scripts/bench-gate.py compare`.

## Derived-table cache calibration

The reasoner's unit-test allocator measures the current thread's live requested heap
before and after populating an isolated derived-table cache. The test counts live
allocations separately to compare the estimate with measured bytes plus 16 bytes
per allocation. It measures shared and unshared tables, spare capacity and hash-table
growth. A separate case measures hash-table storage after evictions leave tombstones.

The one-university LUBM diagnostic uses the `reasoning_latency` harness to check answers
against materialization and compare the resulting cache estimates. It uses two rounds,
two timed runs and eight Rayon threads on one Boat worker. The [report](RESULTS.md#derived-table-cache-calibration)
records the measured heap and the cache estimates from the diagnostic.

The concurrent-resize diagnostic warms 1,024 tables and keeps a caller handle to
each. Every table has one eight-fact chunk and a 512-byte demand key. Three reader
threads look up the newest table while the writer shrinks the cache to 768
entries. Each implementation uses the capacity that leaves those 768 entries.
The harness records the resize duration and the slowest overlapping lookup for
each trial, and verifies that the readers miss zero times. Each binary runs in
two processes of 24 trials each, in mirrored order on the same five pinned Intel
cores. The [run record](runs/derived-table-cache-resize-atlas/record.json) records
the input settings, build identities and samples.
To reproduce it, use the recorded Cargo manifest and lockfile to make a standalone
package. Copy the harness to `src/main.rs`, the measured cache source to
`src/tables.rs` and `sparkles-budget/src/sizes.rs` to `src/sizes.rs`. Build each arm
with `mbx build --release --offline` and run the binaries in the recorded order.

## The OWL 2 RL reference

Nemo, the Datalog engine of TU Dresden, is the reference for the correctness and speed of
the `owl-rl` and `rdfs` materializations. Nemo is licensed under Apache-2.0 or MIT, and the flake
builds version 0.10.1 as `.#nemo` from the project's release binaries, which
`nix/reasoners` pins by the SHA-256 sums that the release publishes. RDFox is not a
reference. Its evaluation agreement allows benchmark results to be published only after
an application to its vendor at least 30 days in advance, and not under its name without
the vendor's approval, so its numbers cannot appear here.

VLog is not a reference either, because it has no pinned build to run. Its project
publishes source tags but no release binaries, and nixpkgs has no package. The build of
its last release, 1.3.7, clones the default branch of its Trident dependency unless
Trident is installed beforehand, and Trident clones its Kognac dependency the same way,
so a pinned build means packaging both projects at fixed commits. The project's Docker
image has only a `latest` tag, which was last pushed before release 1.3.6, so it names
no release.

Nemo has no built-in OWL 2 RL. `scripts/rl-reference/owl2rl.rls` writes the OWL 2 RL/RDF
rules of [OWL 2 Profiles section 4.3](https://www.w3.org/TR/owl2-profiles/#Reasoning_in_OWL_2_RL_and_RDF_Graphs_using_Rules)
as a Nemo program, transcribed from the recommendation's tables with their rule names.
The program follows these conventions, which Sparkles' rule set shares.

- The closure is an RDF graph. A rule is not applied when its conclusion would have a
  literal as subject or a literal or blank node as predicate, so no generalized triple is
  derived. Each conclusion of a rule with several conclusions is checked on its own.
- The rules eq-ref, dt-eq and dt-diff are left out, and no rule derives a reflexive
  `owl:sameAs` triple, including the rules whose conclusion has a variable property.
  Sparkles states the canonical form of each literal value of a key, an inverse
  functional property or a literal `owl:hasValue`, which is dt-eq followed by eq-rep-o,
  and an input with such a value in another form gives those facts on Sparkles' side
  only, which roadmap [item 1741](../../ROADMAP.md) covers.
- A list is read only when it ends at `rdf:nil`, as the LIST expansion of the
  recommendation requires. The rules whose conclusion is false check consistency and derive no
  triple, so they are left out too.
- The rule dt-type2 is kept as a relation that the rule cls-svf1 reads for data values.
  The relation gives each literal the datatypes of OWL 2 RL whose value space holds its
  value.
- The rules prp-spo2, prp-key and cls-int1 take lists of any length.

The program changes how two rules are evaluated, not what they derive. The schema
vocabulary is read through binary relations, which keeps Nemo's joins on small tables.
The rule prp-trp extends a path by one triple that another rule derived, instead of
joining two derived paths. On OWL2Bench's symmetric and transitive
`hasSameHomeTownWith`, whose closure is a clique of about 1,100 people, the join of two
paths ran out of a 12 GiB limit, and with the linear form the whole program needs less
than 1 GiB.

Nemo normalizes literal values, so that `"01"^^xsd:int` and `"1"^^xsd:long` become one
value, and it renames blank nodes. `scripts/rl-reference/rl_terms.py` therefore replaces
each literal and blank node of the input with an IRI before Nemo reads it, describes each
literal in a second file, and maps the IRIs back in Nemo's output. The input is the
default graph as Sparkles stores it after the load, so both engines read the same terms.

The `rdfs` profile has a reference of its own. `scripts/rl-reference/rdfs.rls` writes the
RDFS entailment rules of [RDF 1.1 Semantics section 9.2.1](https://www.w3.org/TR/rdf11-mt/#patterns-of-rdfs-entailment-informative)
with the axiomatic triples that Sparkles' `rdfs` rule set states. Like Sparkles, the
program derives generalized triples, whose subject is a literal or whose predicate is a
literal or blank node, and uses them as premises, but it writes only the RDF triples of
the closure. A generalized triple can lead to an RDF one, as when a property's
superproperty is a blank node with a domain. The recommendation's axioms type
every container membership property `rdf:_n`, and the program states `rdf:_1` to `rdf:_3`
and types those that the data uses, as Sparkles does. It leaves out rdfs1 and the
datatype rules rdfD1 and rdfD2, which Sparkles' rule set also leaves out.

`scripts/rl-reference/compare.sh` compares the derived graphs triple for triple in two
ways. The aligned comparison adds `scripts/rl-reference/sparkles-extensions.rls` to the
program, which restates what Sparkles' `owl-rl` rule set adds to the OWL 2 RL rules, as
section 4.3 allows. These are axiomatic triples of RDFS and of the OWL vocabulary, the
RDFS rules that make every property an `rdf:Property` and every class a subclass of
itself and of `rdfs:Resource`, the symmetry of `owl:inverseOf` with the domains, ranges
and functional characteristics it carries over, functional and inverse functional
subproperties, and the `owl:equivalentClass` and `owl:equivalentProperty` of classes and
properties that are `owl:sameAs`, and the subsumption of the OWL 2 RL datatypes by their
value spaces, through which a datatype range entails the ranges of the datatypes that
contain it. Sparkles states a reflexive `owl:equivalentClass` and
`owl:equivalentProperty` only for declared classes and properties, so the aligned program
also leaves out the cases of scm-eqc2 and scm-eqp2 whose two classes or properties are the
same. The aligned closure must equal Sparkles' closure. The core comparison runs the W3C
program alone, and each of its triples must be in Sparkles' closure. A difference that is
understood is listed in `scripts/rl-reference/known.tsv` with its explanation, and any
other difference fails the comparison. With `PROFILE=rdfs` the script runs `rdfs.rls`
alone, whose derived graph must equal Sparkles' `rdfs` closure. The encoding refuses input whose IRIs use the
encoded namespaces. It checks each literal's lexical form against its own datatype, with
calendar and time zone bounds for dates and the alphabets of the binary types, and gives an
ill-typed literal no datatype. The value of a valid literal then decides which datatypes'
value spaces hold it.

`mise run test:rl-reference` compares the closures of the premise ontologies of the W3C
OWL 2 test cases that list the RL profile. `mise run bench:rl-reference lubm 1` or
`owl2bench 1` generates the data with the suite's runner, compares the closures, and
then times both engines for `--runs` rounds. `--profile rdfs` times the `rdfs` profile
instead, and `--profile all` times both on the same data. The data is shared, and each
profile writes its databases, logs and results under a directory of its own name.

- A full materialization runs Nemo's aligned program on the encoded input and then
  `sparkles infer --full` on a fresh copy of the loaded store, on one thread and on all
  cores. Nemo evaluates its rules on one thread and has no setting for threads.
- Every timed full run must derive as many triples as the closure check found, which
  Sparkles reports and Nemo's output file holds. In the first round each of Sparkles'
  derived graphs is also compared triple for triple with that round's Nemo closure, so
  every thread count is checked whole. A run that disagrees stops the benchmark. A run
  that did not finish, and a check that therefore could not run, are listed in
  `results/unverified.txt`. The summary then does not claim agreement for every run, and
  the runner exits with status 1 once it has written the results.
- Incremental maintenance takes every hundredth data triple outside the RDF, RDFS and OWL
  vocabularies as the change. It inserts the change into the materialized store without
  it and deletes it from the materialized store with it, and times `sparkles infer` after
  each update. Nemo has no incremental maintenance, so its baseline is a full run on the
  data after the update. The first round compares each maintained closure with Nemo's
  closure of the same data. Each later round's insertion must derive as many triples as
  the full closure, and its deletion and Nemo's run without the change as many as
  Nemo's first closure without the change. `--no-incremental` leaves these runs out.
- GNU time gives each run's wall time and peak resident memory, and each run has its own
  memory-limited systemd scope and a deadline. A run is recorded as out of memory only
  when the scope's `memory.events` records an out-of-memory kill in the scope. The
  closure check and the materializations that prepare the incremental runs have the same
  limit and deadline. At the deadline the engine gets SIGTERM and, 30 seconds later, SIGKILL, and
  no process of a run outlives it. Sparkles' time starts from a loaded store and includes
  writing the derived graph to it. Nemo's time includes reading the encoded N-Triples and
  writing the derived triples, and its own report gives the reasoning time apart.

Every `sparkles infer` of the comparison and of the timed runs takes its `--max-inferred`
from the task's `--max-inferred` flag, which the scripts read as the `MAX_INFERRED`
environment variable. Its default of 0 sets no limit, because the closure of OWL2Bench at
five universities passes the command's own default of 50 million derived triples, and the
memory limit of each run's scope bounds the run instead. `rl_terms.py` sorts each decoded
closure and each side of a comparison on disk with GNU sort, which has a buffer of 1 GiB,
and merges the sorted files, so it holds no closure in memory. What it still holds grows
with the encoded literals and blank nodes of the input and with the distinct predicates of
the differences, not with the size of the closure. Once the comparison agrees, the runner
removes its derived files and its encoded input and keeps their counts in
`compare/diff.json` and `compare/core.json`. Each check's derived graphs are removed once
they agree, and a check that fails keeps them, so the exported graphs of passed checks do
not accumulate.

The runner writes every run to `<profile>/results/rl-reference.json` in its working
directory, with the host's processor, memory and kernel, the Sparkles binary's version,
commit and SHA-256, Nemo's version and the run's configuration, including whether each
run had a memory-limited scope. It writes the medians to
`<profile>/results/summary.md`.

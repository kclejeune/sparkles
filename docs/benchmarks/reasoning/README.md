---
description: Methodology for LUBM query benchmarks over materialized closures and the cost of computing closures.
---

# LUBM and reasoning

LUBM(100) measures SPARQL query latency across five engines on the same precomputed OWL 2 RL closure (24,312,703 triples) under the [reference setup](../reference/README.md#setup), with all five engines agreeing on all 14 queries. Separate runs evaluate OWL 2 RL closure materialization against Nemo 0.10.1, OWL 2 QL rewriting against Ontop 5.5.0, incremental maintenance, and query-time reasoning ([rewrite gate](../../BENCHMARKING.md#rewrite-gates) via `mise run bench:reasoning-latency`).

On Forge, Sparkles finishes LUBM(100) RL closure in 21.08 s at 20 threads versus 305.34 s total for single-threaded Nemo 0.10.1 (using 3,085 vs 4,235 MiB RAM) and beats Ontop 5.5.0 on verified LUBM (25.58x geomean) and NPD (71.35x geomean) QL queries. Nemo uses less peak RAM on smaller RL inputs and on OWL2Bench(5) on Atlas (2,933 vs 9,808 MiB), and OWL2Bench `q20` is excluded for extra reflexive rows.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#lubm)

[OWL 2 QL query checks](RESULTS.md#owl-2-ql-query-answers) compare Sparkles' OWL 2 QL
rewriter against Ontop 5.5.0 over H2 on LUBM, NPD and OWL2Bench on quiet `forge`. The
[OWL 2 RL reference comparison](RESULTS.md#against-nemo) compares derived closures and
materialization timings against Nemo 0.10.1.

## Directed closure

The [directed closure comparison](RESULTS.md#directed-closure) times derivation
of one transitive property in an in-memory store. A chain of consecutive vertices
forms the input. The cycle adds a return edge, the chord adds a further edge
from vertex 0 to 3, and the mixed graph closes the first and last quarters of
the chain separately. Loading and answer hashing fall outside the timer.

Both release builds in each pair used Rust 1.99.1 on `wally` with the same lock
file and driver. The [shortcut source hashes](records/closure-1753/sources.txt)
identify the `12113680c` and `019b66b63` binaries, and the
[component source hashes](records/closure-1753-d359588bd/sources.txt) and
[host CPU inventory](records/closure-1753-d359588bd/cpu.txt) identify the
`0a5ce3938` and `d359588bd` binaries on `forge`. Quiet `forge` ran each executable
in a fresh process with one thread, closure operators enabled and a 2 GiB
reasoning limit. Two warm-up pairs preceded 30 pairs alternating AB and BA.
The driver checked the derived count and set digest on every invocation.
Each interval uses the median of the paired time ratios in 10,000 bootstrap
resamples of the 30 measured pairs with seed 1753.

## Derived-table cache calibration

Unit-test allocator checks compare live requested heap (plus 16 B per allocation) against
the derived-table cache's estimate across shared tables, spare capacity and hash-table
growth. A Boat diagnostic verifies LUBM(1) demand answers against materialization, and a
pinned five-core Atlas microbenchmark measures concurrent cache shrink (1,024 to 768
borrowed entries) under three reader threads ([record](runs/derived-table-cache-resize-atlas/record.json)).
See [results](RESULTS.md#derived-table-cache-calibration).

## The OWL 2 RL reference

Nemo 0.10.1 (Apache-2.0/MIT, pinned as `.#nemo`) serves as the correctness and speed
reference for `owl-rl` and `rdfs` materialization. RDFox is excluded because its evaluation
license restricts publishing named results without written approval, and VLog lacks pinned
release binaries. RDFox would be reconsidered only if Nemo proved inadequate and written
permission to publish named results were obtained.

`scripts/rl-reference/owl2rl.rls` and `rdfs.rls` transcribe the W3C OWL 2 RL/RDF and RDFS
rules into Nemo. `scripts/rl-reference/rl_terms.py` encodes literals and blank nodes as
IRIs before Nemo runs so Nemo's literal normalization and blank-node renaming do not alter
RDF 1.1 terms, then maps them back and compares sorted closures on disk.
`scripts/rl-reference/compare.sh` checks both the W3C core subset and Sparkles' aligned
vocabulary extensions (`sparkles-extensions.rls`), omitting `eq-ref`, `dt-eq`, `dt-diff`,
consistency-only rules and generalized triples outside RDF (RDFS still uses generalized
triples internally).

In `mise run bench:rl-reference`, Sparkles runs `sparkles infer --full --max-inferred 0`
from a loaded store (1 and 20 threads), including writing the derived graph. Nemo runs
single-threaded and its wall time includes reading encoded N-Triples and writing derived
triples, alongside its separately reported reasoning time. Every timed run verifies closure
counts and round-one triple-for-triple equality against Nemo inside memory-capped systemd
scopes, halting on any disagreement. Incremental checks insert and delete 1% of non-schema
data triples against Nemo's full recomputation.

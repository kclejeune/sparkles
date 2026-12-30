---
description: Methodology for LUBM query benchmarks over materialized closures and the cost of computing closures.
---

# LUBM and reasoning

LUBM(100) measures SPARQL query latency across five engines on the same precomputed OWL 2 RL closure (24,312,703 triples) under the [reference setup](../reference/README.md#setup), with all five engines agreeing on all 14 queries. Separate runs evaluate OWL 2 RL materialization against Nemo 0.10.1, OWL 2 QL rewriting against Ontop 5.5.0, incremental maintenance, and query-time reasoning ([rewrite gate](../../BENCHMARKING.md#rewrite-gates) via `mise run bench:reasoning-latency`).

On the Intel Core i5-13500 reference host, Sparkles finishes LUBM(100) RL closure in 21.08 s at 20 threads versus 305.34 s total for single-threaded Nemo 0.10.1 (3,085 vs 4,235 MiB RAM) and beats Ontop 5.5.0 on verified LUBM (33.44× geomean) and NPD (69.91× geomean) QL queries. Nemo uses less peak RAM on smaller RL inputs and on OWL2Bench(5) on a second dedicated Intel Core i5-13500 host (2,933 vs 9,808 MiB), and OWL2Bench `q20` is excluded for extra reflexive rows.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md) · [Harness](../../BENCHMARKING.md#lubm)

[OWL 2 QL query checks](RESULTS.md#owl-2-ql-query-answers) compare Sparkles' OWL 2 QL rewriter against Ontop 5.5.0 over H2 on LUBM, NPD, and OWL2Bench on the reference host. The [OWL 2 RL reference comparison](RESULTS.md#against-nemo) compares derived closures and materialization timings against Nemo 0.10.1.

## Directed closure

The [directed closure comparison](RESULTS.md#directed-closure) times derivation of one transitive property in an in-memory store. A chain of consecutive vertices forms the input: the cycle adds a return edge, the chord adds an edge from vertex 0 to 3, and the mixed graph closes the first and last quarters of the chain separately. Loading and answer hashing fall outside the timer.

Each compared pair used release builds compiled with Rust 1.99.1 on a 32 GiB Intel Core i7-12800H workstation with the same lock file and driver. The [shortcut source hashes](records/closure-1753/sources.txt), [component source hashes](records/closure-1753-d359588bd/sources.txt), and [host CPU inventory](records/closure-1753-d359588bd/cpu.txt) identify the tested binaries and hardware.

The quiet Intel Core i5-13500 reference host ran each binary in a fresh single-threaded process with closure operators enabled and a 2 GiB reasoning limit. Two warm-up pairs preceded 30 alternating AB and BA pairs, checking the derived count and set digest on every invocation. Confidence intervals use the median of paired time ratios across 10,000 bootstrap resamples (seed 1753).

## Derived-table cache calibration

Unit-test allocator checks compare live requested heap (plus 16 B per allocation) against the derived-table cache's estimate across shared tables, spare capacity, and hash-table growth. A Boat diagnostic verifies LUBM(1) demand answers against materialization, and a pinned five-core Intel Core i5-13500 microbenchmark measures concurrent cache shrink (1,024 to 768 borrowed entries) under three reader threads ([record](runs/derived-table-cache-resize-atlas/record.json)). See [results](RESULTS.md#derived-table-cache-calibration).

## The OWL 2 RL reference

Nemo 0.10.1 (Apache-2.0/MIT, pinned as `.#nemo`) serves as the correctness and speed reference for `owl-rl` and `rdfs` materialization. RDFox is excluded because its evaluation license restricts publishing named results without written approval, and VLog lacks pinned release binaries.

- **Rule transcription:** `scripts/rl-reference/owl2rl.rls` and `rdfs.rls` transcribe the W3C OWL 2 RL/RDF and RDFS rules into Nemo. `scripts/rl-reference/rl_terms.py` encodes literals and blank nodes as IRIs before Nemo runs so literal normalization and blank-node renaming do not alter RDF 1.1 terms, then maps them back and compares sorted closures on disk.
- **Rule subset:** `scripts/rl-reference/compare.sh` checks both the W3C core subset and Sparkles' aligned vocabulary extensions (`sparkles-extensions.rls`). It omits `eq-ref`, `dt-eq`, `dt-diff`, consistency-only rules, and generalized triples outside RDF (RDFS still uses generalized triples internally).
- **Timing and verification:** in `mise run bench:rl-reference`, Sparkles runs `sparkles infer --full --max-inferred 0` from a loaded store at 1 and 20 threads, including writing the derived graph. Nemo runs single-threaded, reporting both total wall time (import, reasoning, export) and reasoning time alone. Every timed run verifies closure counts and round-one triple-for-triple equality inside memory-capped systemd scopes, halting on any disagreement. Incremental checks insert and delete 1% of non-schema data triples against Nemo's full recomputation.

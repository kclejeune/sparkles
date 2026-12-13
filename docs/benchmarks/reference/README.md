---
description: Shared reference hardware, engine versions, timing rules and answer verification applied across Sparkles benchmark reports.
---

# Reference setup and methodology

These defaults apply to the reference engine comparisons. Workload reports
specify exceptions, including placement and memory limits for full DBpedia,
bindings, remote hosts and model evaluations. [BENCHMARKING.md](../../BENCHMARKING.md)
covers the harnesses.

| Context | Reference setting |
|---|---|
| Host | `forge` has an Intel Core i5-13500 with 6 performance and 8 efficiency cores, 20 threads, 16 GiB RAM and an NVMe SSD. |
| Bindings | `atlas` uses the same CPU. |
| OS | Reference runs use NixOS. Each record identifies the kernel. |
| Sparkles | 0.1.0, release builds with default features, rustc 1.98 and 1.99. |
| Servers | QLever 0.5.48, Fluree 4.2.2, Oxigraph 0.5.11 and Apache Jena TDB2 6.2.0 with Fuseki 5.1.0. |
| Libraries | Jena 5.6.0 for TDB2 and TIM, pyoxigraph and Oxigraph JavaScript 0.5.11, rdflib 7.6.0 and N3.js 2.13.11 with Comunica 5.4.1. |
| Provenance | Reports identify hosts, dates and builds. Undated sections use `forge` runs from 2026-10-03 to 2026-10-09. |

## Methodology and reproduction

### Setup

`scripts/gen-data.py N` generates about 10.5 triples per person, including
organisations, documents, typed literals, language-tagged titles, `foaf:knows`
and citation graphs, and a small OWL class hierarchy. At 100,000 people the
dataset has 1.05M triples. At 1,000,000 it has 10.5M triples in 1.12 GB of
N-Triples. The published synthetic comparison used 28 queries. Check each
record for the query set. `scripts/bench.sh` also covers expressions in
BIND, ORDER BY and aggregate arguments alongside scans, counts, joins,
OPTIONAL, paths, subqueries, grouping, sorting and point lookups.

| Measurement | Procedure |
|---|---|
| Isolation | Each engine runs alone in a 12 GiB systemd scope without swap. The client uses CPU 11, the last performance core. Servers are unpinned. |
| Storage | Run `fstrim` before each timed batch. Runs before 2026-10-23 relied on weekly trim. |
| Page cache | The OS page cache stays warm except in cold runs, which evict only the engine's files with `posix_fadvise`. |
| Query latency | Hyperfine 1.20 timed SPARQL POSTs returning TSV. The mean ± σ in ms covers 10 runs after 2 warm-ups, including `curl` startup and the round trip of about 3.5 ms. |
| Update latency | An untimed `DELETE DATA` precedes a single-triple `INSERT DATA` into a named graph. ASK checks the state before and after. |
| Throughput and memory | Sixteen unpinned `curl` clients send 160 `star-join` requests. The harness records peak server RSS during the run and RSS 2 s later. |
| Ranking | Differences within 10% count as ties. The reference tables report neither significance tests nor confidence intervals. |

A refresh can reuse peer results only with the same version, binary and host.
`bench-record.py build --reuse` enforces this, records dates, host and harness
under `manifest.reused` and checks the fresh Sparkles answers against peers.

Result caching is disabled throughout.

- Sparkles runs `sparkles serve --result-cache-mb 0` with other settings at their defaults.
- Jena loads with `tdb2.tdbloader` and serves with Fuseki and `-Xmx8G`. Fuseki has no result cache.
- QLever uses `-m 8G -j 16 --cache-max-size-single-entry 0B` and clears its cache before each timed run.
- Fluree loads with `fluree create bench --from data.nt --chunk-size-mb 16` and serves
  with `fluree server run`, `FLUREE_CACHE_MAX_MB=4096` and `FLUREE_PATH_MAX_VISITED=20000000`.
  Its default 1M traversal cap rejects `knows-reach` at 10.5M. Fluree has no result cache.
  The reference runs used the checksum-verified release binary. The flake's
  `nix/fluree.nix` patches the same Linux archive for nixpkgs glibc, changing the SHA-256.
- Oxigraph runs `oxigraph load`, `oxigraph optimize` and `oxigraph serve --timeout-s 600`.
  Piping N-Triples on standard input preserves blank node labels that `--file`
  splits across parallel chunks in 0.5.11.

### Answer checks

Before timing, `scripts/bench-answers.py` fetches each answer as SPARQL JSON.
It checks row counts and fingerprints solution multisets both by RDF term identity
and by numeric value to 12 significant digits. `export-500k` uses `LIMIT` without
`ORDER BY`, so only its row count is checked.

A † excludes a value disagreement with the majority unless an independent
oracle accepts the answer. A ‡ normally marks equal values with different RDF
terms. Local table notes take precedence. Agreement alone cannot prove correctness.
Full DBpedia's `births-by-decade` counts of 165 and 171 remain unresolved because
no independent check was retained.

### Engine failures

The reports count these failures as engine results.

- Fuseki 5.1 answers `knows-reach` with HTTP 500 after a `StackOverflowError` in its
  property-path engine at 1.05M and 10.5M. In one 10.5M run, that failure left TDB2's node
  table cache locked and every subsequent Fuseki query timed out.
- Fluree 4.2.2 exceeds the 12 GiB memory limit on `optional-chain` at 10.5M, both on the
  freshly loaded store and on the changed store in `updates` mode, and is killed by the
  kernel.
- QLever 0.5.48 keeps updates in memory. In a one-minute smoke run of the long write
  harness, its RSS reached 27 GiB after about 2,300 write requests and the kernel killed
  it, so long write runs enforce `SERVER_MEM_MAX`.
- QLever and Fluree were killed during SP²Bench `q4` at 10M triples during the answer
  check that ran all five servers concurrently.
- QLever 0.5.48 answers RDF/XML requests with HTTP 406, so it cannot run BSBM's Explore
  mix, whose driver requests DESCRIBE and CONSTRUCT results only as RDF/XML. In BSBM smoke
  runs with 500 products on a development machine, QLever's server crashed twice with
  SIGSEGV in Boost.Asio's epoll reactor (once with one client in Explore and once with
  four clients in Business Intelligence).

### What the benchmarks do not cover

| Gap | Details |
|---|---|
| Scale | English DBpedia at 1.24 billion triples is the largest dataset. Only its 28.7 GiB index under a 14 GiB limit exceeds RAM. |
| Compression | QLever targets 10⁹–10¹¹ triples on Wikidata and UniProt, where lazy evaluation, FSST and IRI encoding matter more. Sparkles' FSST measurements stop at DBpedia 50M. |
| Data larger than RAM | With spill enabled, cursor sorts, groupings, DISTINCT and joins can spill. Eager state beyond its budget still fails. |
| Standard suites | Reference runs cover SP²Bench 10M, LUBM(100) and BSBM Explore and BI 10M. BI driver cells await a rerun on the current engine. |
| Untested scales | BSBM and SP²Bench at 100M, LUBM(1000) and OWL2Bench lack peer query comparisons. |
| Workload coverage | The 28 synthetic queries use a regular graph. LDBC, WatDiv stress testing and the Wikidata query log have no harness. |
| Long write runs | Hours of sustained writes and compaction under load have not been compared across engines. `scripts/bench-longwrite.sh` has run only at smoke scale. |
| Spatial and query-time reasoning | GeoSPARQL workloads and query-time reasoning have no peer comparisons. |
| Result caches | Every published comparison runs with result caches disabled. |
| Other hardware | Most comparisons use the reference Intel host. Cloud and development-laptop measurements are identified separately. Broader hardware coverage remains open. |

### Reproducing

[BENCHMARKING.md](../../BENCHMARKING.md) covers modes, outputs and local
and remote regression runs. Use the recorded revisions and settings for
the published comparisons.

- `mise run bench [people] [workdir]` or `scripts/bench.sh` runs the synthetic suite.
  `--engines NAME` re-measures one engine and merges it into an existing run, and
  `--answers-only` checks every engine's answers without timing (`ENGINES` and
  `ANSWERS_ONLY=1` for `scripts/bench.sh`).
- `mise run bench:watdiv [scale]` runs WatDiv, and `scripts/bench-text.sh` runs the
  full-text comparison.
- `mise run bench:sp2b 10m`, `mise run bench:lubm 100` and
  `SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 10m` run the standard suites. Each
  writes a result record and run manifest naming the Sparkles commit, engine versions and
  data checksums, and `scripts/bench-regressions.py compare` compares two records.
- `mise run bench:billion full` runs DBpedia. Run it on a quiet machine right after
  `fstrim` so an untrimmed SSD does not stall loads or slow cold lookups.
  `scripts/bench-billion.sh` records the last trim, free space and I/O pressure, and warns
  if the trim is more than two days old or less than 30% of the file system is free.
- `mise run bench:bindings` runs the JVM, Python and Node.js comparison, and
  `mise run bench:jena` runs ordinary Jena use cases.
- `mise run bench:backup` runs backup measurements, and `scripts/geosparql-benchmark.sh`
  runs the GeoSPARQL Compliance Benchmark.
- Run each engine alone. Stop every server by its PID or port before starting the next,
  and keep builds and other benchmarks off the host.

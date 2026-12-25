---
description: Shared reference hardware, engine versions, timing rules and answer verification applied across Sparkles benchmark reports.
---

# Reference setup and methodology

These shared defaults apply to the published comparisons unless a workload page states an
exception (such as memory caps for full DBpedia, separate hosts or model evaluations).
[BENCHMARKING.md](../../BENCHMARKING.md) covers harness commands, flags and remote runs.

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

| Measurement | Procedure |
|---|---|
| Isolation | Each engine runs alone in a 12 GiB systemd scope without swap. The client uses CPU 11 (last performance core); servers run unpinned. |
| Storage | `fstrim` runs before each timed batch. Runs before 2026-10-23 relied on weekly trim. |
| Page cache | Warm OS page cache except cold runs, which restart the server and evict engine files via `posix_fadvise`. |
| Query latency | Hyperfine 1.20 times SPARQL HTTP POSTs (TSV, mean ± σ ms, 10 runs after 2 warm-ups, ~3.5 ms `curl` overhead). |
| Serialization | SELECT timers request TSV. Fluree returns unquoted TSV while typed checks use JSON, so Fluree ratios are native endpoint times. |
| Update latency | Untimed `DELETE DATA` precedes single-triple `INSERT DATA` into a named graph; ASK verifies state before and after. |
| Throughput and memory | Sixteen unpinned `curl` clients send 160 `star-join` requests. Peak RSS during the run and RSS 2 s later are recorded. |
| Ranking | Differences within 10% count as ties. Reference tables omit significance tests and confidence intervals. |
| Reuse | `bench-record.py build --reuse` reuses peers only on matching version, binary and host, logs `manifest.reused` and re-checks Sparkles answers. |

Result caching is disabled on every engine:

- Sparkles runs `sparkles serve --result-cache-mb 0` with other settings at defaults.
- Jena loads with `tdb2.tdbloader` and serves via Fuseki with `-Xmx8G` (no result cache).
- QLever uses `-m 8G -j 16 --cache-max-size-single-entry 0B` and clears its cache before each timed run.
- Fluree loads with `fluree create bench --from data.nt --chunk-size-mb 16` and serves with `FLUREE_CACHE_MAX_MB=4096` and `FLUREE_PATH_MAX_VISITED=20000000` (its default 1M traversal cap rejects `knows-reach` at 10.5M). Reference runs used the checksum-verified release binary. `nix/fluree.nix` patches the same Linux archive for nixpkgs glibc, changing its SHA-256.
- Oxigraph runs `oxigraph load`, `oxigraph optimize` and `oxigraph serve --timeout-s 600`. Piping N-Triples on standard input preserves blank node labels that `--file` splits across parallel chunks in 0.5.11.

### Answer checks

Before timing, `scripts/bench-answers.py` fetches each answer as SPARQL JSON and checks
row counts plus solution multiset fingerprints by both RDF term identity and numeric value
(to 12 significant digits). Queries using `LIMIT` without `ORDER BY` (such as `export-500k`
and `export-1m`) check row counts only.

A † excludes a value disagreement with the majority unless an independent source oracle
accepts the answer. A ‡ marks equal values returned as different RDF terms (for example,
QLever's `xsd:int` vs `xsd:integer` or canonicalized `xsd:decimal`). Local table notes
take precedence. Majority agreement screens for differences without proving correctness.
Full DBpedia's `births-by-decade` counts of 165 and 171 remain unresolved because no
independent check was retained.

### Engine failures

Reports count these verified failures as engine results rather than omitting them:

- Fuseki 5.1 returns HTTP 500 (`StackOverflowError`) on `knows-reach` at 1.05M and 10.5M under its default thread stack. In one 10.5M run, that failure left TDB2's node table cache locked and timed out subsequent queries.
- Fluree 4.2.2 exceeds the 12 GiB memory cap on `optional-chain` at 10.5M (fresh and changed stores) and is OOM-killed.
- QLever 0.5.48 keeps updates in memory. In a one-minute long-write smoke run, its RSS reached 27 GiB after ~2,300 writes before OOM-kill, so long write runs enforce `SERVER_MEM_MAX`.
- QLever and Fluree were OOM-killed on SP²Bench `q4` at 10M during the concurrent five-server answer check.
- QLever 0.5.48 returns HTTP 406 on RDF/XML requests, preventing it from running BSBM Explore's standard mix, and crashed with SIGSEGV in Boost.Asio's epoll reactor during BSBM smoke and isolated SELECT-only retries.

### Coverage limits

- Scale: English DBpedia (1.24B lines, 28.7 GiB index under a 14 GiB cap) is the only
  dataset exceeding RAM.
- Compression: QLever targets 10⁹–10¹¹ triples where FSST and IRI encoding dominate;
  Sparkles' FSST runs stop at DBpedia 50M.
- Memory overflow: cursor sorts, groupings, DISTINCT and joins spill when enabled; eager
  state above its budget fails.
- Standard suites and scales: BSBM BI driver cells lack qualified peer runs; 100M BSBM,
  100M SP²Bench and LUBM(1000) lack peer query comparisons. OWL2Bench covers QL vs Ontop
  5.5.0 and RL vs Nemo 0.10.1.
- Workload gaps: the 28 synthetic queries use a regular graph; LDBC, WatDiv stress and
  Wikidata logs lack harnesses. Multi-hour writes ran only at smoke scale.
- Unranked features: GeoSPARQL and on-demand RL/RDFS have no peer comparisons; all
  published runs disable result caches.
- Hardware: most reference runs use Intel Core i5-13500 (`forge` and `atlas`); cloud,
  Boat and laptop runs are labeled separately.

### Reproducing

[BENCHMARKING.md](../../BENCHMARKING.md) documents all `mise run` tasks, harness scripts,
dataset generators, `fstrim` preconditions and regression comparisons. Run each engine
alone using the recorded revisions and settings, stopping every server by PID or port
before starting the next and keeping competing heavy work off the host.

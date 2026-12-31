---
description: Shared reference hardware, engine versions, timing rules and answer verification applied across Sparkles benchmark reports.
---

# Reference setup and methodology

These shared defaults apply to the published comparisons unless a workload page states an
exception, such as memory caps for full DBpedia, separate hosts, or model evaluations.
[BENCHMARKING.md](../../BENCHMARKING.md) covers harness commands, flags, and remote runs.

| Context | Reference setting |
|---|---|
| Host | Reference Intel Core i5-13500 host with 6 performance and 8 efficiency cores, 20 threads, 16 GiB RAM, and an NVMe SSD. |
| Bindings | The ten-engine 1,052,807-triple bindings run uses the reference Intel Core i5-13500 host. Retained 105k-triple single-thread JNI point-operation baselines used a second dedicated Intel Core i5-13500 host with the same CPU. |
| OS | Reference runs use NixOS. Each record identifies the kernel. |
| Sparkles | 0.1.0, release builds with default features, rustc 1.98 and 1.99. |
| Servers | QLever 0.5.48, Fluree 4.2.2, Oxigraph 0.5.11, and Apache Jena TDB2 6.2.0 with Fuseki 5.1.0. |
| Libraries | Jena 5.6.0 for TDB2 and TIM, pyoxigraph and Oxigraph JavaScript 0.5.11, rdflib 7.6.0, and N3.js 2.13.11 with Comunica 5.4.1. |
| Provenance | Reports identify hosts and builds. Undated legacy sections use the initial Intel Core i5-13500 baseline. |

## Methodology and reproduction

### Setup

- **Isolation:** each engine runs alone in a 12 GiB systemd scope without swap. The client uses CPU 11 (last performance core) while servers run unpinned.
- **Storage:** `fstrim` runs before each timed batch. Older legacy runs relied on weekly trim.
- **Page cache:** warm OS page cache except cold runs, which restart the server and evict engine files via `posix_fadvise`.
- **Query latency:** Hyperfine 1.20 times SPARQL HTTP POSTs (TSV, $\text{mean} \pm \sigma$ ms, 10 runs after 2 warm-ups, ~3.5 ms `curl` overhead).
- **Serialization:** SELECT timers request TSV. Fluree returns unquoted TSV while typed checks use JSON, so Fluree latencies are native endpoint times rather than format-matched ratios.
- **Update latency:** untimed `DELETE DATA` precedes single-triple `INSERT DATA` into a named graph, with ASK verifying state before and after.
- **Throughput and memory:** sixteen unpinned `curl` clients send 160 `star-join` requests. Peak RSS during the run and RSS 2 s later are recorded.
- **Ranking:** differences within 10% count as ties. Reference tables omit significance tests and confidence intervals.
- **Reuse:** `bench-record.py build --reuse` reuses peers only on matching version, binary, and host, logs `manifest.reused`, and re-checks Sparkles answers.

Result caching is disabled on every engine:

- **Sparkles:** runs `sparkles serve --result-cache-mb 0` with other settings at defaults.
- **Jena:** loads with `tdb2.tdbloader` and serves via Fuseki with `-Xmx8G` and no result cache.
- **QLever:** uses `-m 8G -j 16 --cache-max-size-single-entry 0B` and clears its cache before each timed run.
- **Fluree:** loads with `fluree create bench --from data.nt --chunk-size-mb 16` and serves with `FLUREE_CACHE_MAX_MB=4096` and `FLUREE_PATH_MAX_VISITED=20000000` (its default 1M traversal cap rejects `knows-reach` at 10.5M). Reference runs used the checksum-verified release binary; `nix/fluree.nix` patches the same Linux archive for nixpkgs glibc, changing its SHA-256.
- **Oxigraph:** runs `oxigraph load`, `oxigraph optimize`, and `oxigraph serve --timeout-s 600`. Piping N-Triples on standard input preserves blank-node labels that `--file` splits across parallel chunks in 0.5.11.

### Answer checks

Before timing, `scripts/bench-answers.py` fetches each answer as SPARQL JSON and compares
row counts and solution multiset fingerprints. Fingerprints check both RDF term identity
and numeric value (to 12 significant digits). Queries using `LIMIT` without `ORDER BY`,
such as `export-500k` and `export-1m`, check row counts only.

A † excludes a value disagreement with the majority unless an independent source oracle
accepts the answer. A ‡ marks equal values returned as different RDF terms, such as
QLever's `xsd:int` versus `xsd:integer` or canonicalized `xsd:decimal`. Local table notes
take precedence.

Majority agreement screens for differences without proving correctness. Full DBpedia's
`births-by-decade` counts of 165 and 171 remain unresolved because no independent check
was retained.

### Engine failures

Reports keep verified failures visible as engine results instead of omitting them:

- Fuseki 5.1 returns HTTP 500 (`StackOverflowError`) on `knows-reach` at 1.05M and 10.5M under its default thread stack. In one 10.5M run, that failure left TDB2's node table cache locked and timed out subsequent queries.
- Fluree 4.2.2 exceeds the 12 GiB memory cap on `optional-chain` at 10.5M (fresh and changed stores) and is OOM-killed.
- QLever 0.5.48 keeps updates in memory. In a one-minute long-write smoke run, its RSS reached 27 GiB after ~2,300 writes before OOM-kill, so long write runs enforce `SERVER_MEM_MAX`.
- QLever and Fluree were OOM-killed on SP²Bench `q4` at 10M during the concurrent five-server answer check.
- QLever 0.5.48 returns HTTP 406 on RDF/XML requests, blocking BSBM Explore's standard mix, and crashed with SIGSEGV in Boost.Asio's epoll reactor during BSBM smoke and isolated SELECT-only retries.

### Coverage limits

- English DBpedia (1.24B lines, 28.7 GiB index under a 14 GiB cap) is the only dataset
  exceeding RAM.
- QLever targets $10^9$ to $10^{11}$ triples where FSST and IRI encoding dominate; Sparkles' FSST
  runs stop at DBpedia 50M.
- Cursor sorts, groupings, DISTINCT, and joins spill when enabled; eager state above its
  budget fails.
- BSBM BI driver cells lack qualified peer runs, and 100M BSBM, 100M SP²Bench, and
  LUBM(1000) lack peer query comparisons. OWL2Bench covers QL against Ontop 5.5.0 and RL
  against Nemo 0.10.1.
- The 28 synthetic queries use a regular graph. LDBC, WatDiv stress, and Wikidata logs
  lack harnesses, and multi-hour writes ran only at smoke scale.
- GeoSPARQL and on-demand RL and RDFS have no peer comparisons, and all published runs
  disable result caches.
- Most reference runs use dedicated Intel Core i5-13500 hosts; cloud, Boat, and laptop
  runs are labeled separately.

### Reproducing

[BENCHMARKING.md](../../BENCHMARKING.md) documents all `mise run` tasks, harness scripts,
dataset generators, `fstrim` preconditions, and regression comparisons. Run each engine
alone using the recorded revisions and settings, stopping every server by PID or port
before starting the next and keeping competing heavy work off the host.

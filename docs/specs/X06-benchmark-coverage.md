# X06: Benchmark coverage and refresh

> **Status:** implemented in part (Phase 1 published)
>
> **Phases:** Phase 1 has shipped its tooling and part of its measurements. The result record,
> the run manifest, `scripts/bench-record.py`, the `compare` subcommand and the BSBM
> (Explore and BI), SP²Bench and LUBM drivers are in the repository. Published forge records
> cover the synthetic suite, SP²Bench, LUBM, Explore, full-text, WatDiv, DBpedia 50M and
> BI, with their answer and provenance limits recorded in BENCHMARKS.md. A standard
> refresh at one head, resolution of the open failures and answer disagreements, and
> regeneration of the BENCHMARKS.md tables from records remain incomplete.
> Phase 2 adds comparative spatial and vector runs, OWL2Bench and long write runs
> with compaction. Its OWL2Bench driver, the Jena rule reasoner comparison and the long
> write harness are built and ran at smoke scale, and its measurements are not done. Phase 3 adds LDBC SNB Interactive and BI and the Wikidata query-log
> replay above 1.24 billion triples. Phase 4 adds LDBC Graphalytics once the graph
> algorithms of F14 exist, and the wider hardware matrix.
>
> **User docs:** [BENCHMARKING.md](../BENCHMARKING.md) documents the harnesses and the commands
> of the full runs, and [BENCHMARKS.md](../BENCHMARKS.md) the methodology.
>
> The sections before the Outcome are the design as written before implementation. The
> [Outcome](#outcome) section at the end records how it landed.

This design was written from the published descriptions of the Berlin SPARQL Benchmark,
SP²Bench, LUBM, OWL2Bench, the LDBC Social Network Benchmark and LDBC Graphalytics, the
Wikidata SPARQL query logs and the paper that describes them, the GeoSPARQL Compliance
Benchmark paper, the ANN-Benchmarks paper, the public documentation of the engines it
compares, and the Sparkles benchmark harnesses and documents:
[BENCHMARKING.md](../BENCHMARKING.md), [BENCHMARKS.md](../BENCHMARKS.md),
`scripts/bench*.sh`, `scripts/bench-watdiv/watdiv.nix`, `scripts/bench-regressions.py`
and `docs/benchmarks/2026-10-04-regressions.json`. It builds on full-text search
([F03](F03-full-text-search/README.md)), vector search ([F04](F04-vector-search.md)), path
search ([F07](F07-path-search.md)), GeoSPARQL ([G01](G01-geosparql/README.md)), automatic
compaction ([C13](C13-automatic-compaction.md)), inference ([C08](C08-inference-freshness.md))
and the streaming executor ([X05](X05-streaming-query-execution.md)). The sources are
listed in §17.

## 1. Summary, goals, non-goals

[BENCHMARKS.md](../BENCHMARKS.md) compares Sparkles with QLever, Fluree, Oxigraph and
Jena TDB2 with Fuseki on a generated suite of 28 queries at 1.05M and 10.5M triples, on
WatDiv at 10.97M triples and on English DBpedia at up to 1.24 billion triples. It also
has full-text comparisons with Fuseki and QLever, and Sparkles-only measurements of
vector search, path search, spatial queries and the GeoSPARQL Compliance Benchmark.
Its section "What the benchmarks do not cover" names the gaps: no data above 1.24
billion triples, LUBM, BSBM, SP²Bench, WatDiv's stress testing and the Wikidata query
log not run, no long runs of writes and compaction against other engines, no spatial or
reasoning comparison with other engines, and one machine.

The roadmap's aim is to lead on every published benchmark that fits an RDF store. That
claim needs the standard benchmarks run the same way as the existing suite, and kept
current as the code changes. This spec defines the suites, the engines each one
compares, the fairness rules, the pinning of data and tools, a common result record,
the refresh protocol and the regression tracking.

**Goals**

1. Run the standard RDF benchmarks (BSBM, SP²Bench, LUBM, OWL2Bench), the graph
   benchmarks that an RDF store can answer (LDBC SNB Interactive and BI, LDBC
   Graphalytics), a replay of real queries (the Wikidata logs), the GeoSPARQL
   Compliance Benchmark against other engines, a vector recall and latency comparison
   in the manner of ANN-Benchmarks, long write runs with compaction, and data above
   1.24 billion triples.
2. Keep the rules of the current suite for every new one: each engine runs alone, no
   result cache, every answer is checked before anything is timed, and every loss above
   10% is listed under "Known tradeoffs".
3. Make every run reproducible from the repository: generators and data pinned by
   checksum, engines pinned by version and checksum, seeds fixed, and the commands in
   [BENCHMARKING.md](../BENCHMARKING.md).
4. Write every result in one machine-readable record, so that runs at different heads
   can be compared by a script and regressions found without reading tables.
5. Refresh the published figures at a defined cadence and when a head changes a measured
   path.

**Non-goals**

- Audited LDBC results. Runs are labelled as derived from the LDBC workloads (§3.6).
- Benchmarks of features Sparkles lacks, beyond recording that they are missing. A suite
  that needs a missing feature waits for it (Graphalytics waits for F14).
- Tuning other engines beyond their documented settings for the workload.
- Continuous benchmarking on every pull request. The A/B harness `scripts/nsc-bench.sh`
  already covers relative checks of one change (§8). Continuous per-PR benchmarking is
  outside the design of this spec, and [ROADMAP](../ROADMAP.md) item 452 plans it in this
  spec's Roadmap follow-ups.
- A dashboard service. The record is JSON in the repository and the tables are Markdown.
  A hosted dashboard is outside the design of this spec, and item 452 plans it in the
  same Roadmap follow-ups.

## 2. Current coverage

| Harness | Data | Engines | Status |
|---|---|---|---|
| `scripts/bench.sh` (modes default, `updates`, `mixed`, `cold`) | `scripts/gen-data.py`, 1.05M and 10.5M triples | Sparkles, Fuseki/TDB2, QLever, Fluree, Oxigraph | Published |
| `scripts/bench-watdiv.sh` | WatDiv v0.6, pinned by `watdiv.nix`, scale 100 | The same five | Published; basic testing only |
| `scripts/bench-billion.sh` | English DBpedia 2022.12, checksums in `scripts/bench-billion/dbpedia-2022.12.tsv` | Sparkles and QLever by default; Fluree, Jena and Oxigraph with `--engines` | Published |
| `scripts/bench-text.sh` | The synthetic data | Sparkles, Fuseki with jena-text, QLever | Published |
| `scripts/bench-vector.sh` | Generated clustered vectors | Sparkles only | Published |
| `scripts/bench-geo.sh`, `scripts/gen-geo.py` | Generated geometries | Sparkles only, index on and off | Published |
| `scripts/geosparql-benchmark.sh` | The GeoSPARQL Compliance Benchmark, fetched at a pinned commit when `SPARKLES_ALLOW_GPL_BENCHMARK=1` | Sparkles only | 187 of 206 |
| `scripts/bench-writes.py` and the durable-commit harness | The synthetic data | Sparkles and Oxigraph, the churn on all five | Published |
| `scripts/bench-regressions.py` | Store copies | One Sparkles binary against another | One record, `docs/benchmarks/2026-10-04-regressions.json` |
| `scripts/nsc-bench.sh`, run by `bench:remote --executor boat:bx_ID` | The synthetic data | Two Sparkles builds on a Boat worker | Not published; A/B only |
| `mise run bench:reasoner`, `bench:shacl`, `bench:bindings`, `bench:backup` | Generated | Sparkles; Jena, pyoxigraph and others in the bindings run | Published |

Each harness writes its own result files (`results/*.json` from hyperfine and the
harness, `results/summary.md`). The 2026-10-04 regression record has its own schema.
There is no common record and no history of runs.

## 3. Suites

Each suite gets a script `scripts/bench-<suite>.sh`, a directory `scripts/bench-<suite>/`
for its pins, mappings and query texts, and a `mise run bench:<suite>` task, in the
pattern of `bench-watdiv.sh`. Each sources `scripts/bench-lib.sh` for the engines'
servers and memory readings, and checks answers with `scripts/bench-answers.py`.

### 3.1 BSBM (Berlin SPARQL Benchmark)

- **Workload.** The Explore use case (a query mix that simulates a customer browsing
  products) and the Business Intelligence use case (analytic queries with grouping).
  The Explore and Update mix is run as a separate measurement under §3.9's write rules.
- **Data.** The BSBM generator at product counts that give about 10M and 100M triples,
  with a fixed seed. Run 1B triples in Phase 3 if the generator's time allows.
- **Engines.** The five of `bench.sh`.
- **Metrics.** Query mixes per hour with 1, 4 and 16 clients, as BSBM reports them, and
  the median and p95 of each query template. The test driver's warm-up runs are kept.
- **Notes.** The driver issues parameterized queries over HTTP, so it measures the
  protocol path the existing suite measures.

### 3.2 SP²Bench

- **Workload.** The 17 SP²Bench queries over DBLP-like data, which stress OPTIONAL,
  FILTER, UNION, negation and large intermediate results.
- **Data.** The SP²Bench generator at 1M, 10M and 100M triples. The generator is
  deterministic for a given size.
- **Engines.** The five of `bench.sh`.
- **Metrics.** Per-query times warm and cold, with a timeout of 600 s. A timeout is a
  reported failure, as in the existing suite.

### 3.3 LUBM

- **Workload.** The 14 LUBM queries. Several need RDFS or OWL inference to return their
  complete answers.
- **Data.** The UBA generator at LUBM(100) and LUBM(1000), with seed 0 and a fixed start
  index, plus the univ-bench ontology.
- **Two measurements.**
  1. *Inference.* Sparkles materializes with `sparkles infer --profile owl-rl` (the
     reasoner's `Profile::OwlRl`) and with `--profile rdfs`. The time, the peak RSS and
     the number of derived triples are reported. Jena's rule reasoners are run where they
     finish within the memory limit. Engines without a reasoner are listed as such.
  2. *Queries.* Every engine loads the same materialized N-Triples that Sparkles wrote,
     so the query comparison is over equal data. The answers are checked against the
     LUBM reference answers where they are published for the scale, and against the
     majority otherwise.
- **Engines.** The five of `bench.sh` for queries.

### 3.4 OWL2Bench

- **Workload.** The OWL2Bench university ontology and data in its OWL 2 RL profile, and
  its SPARQL queries. The EL, QL and DL profiles are run only where the RL subset
  materialization gives a defined answer, and the report says which.
- **Data.** The OWL2Bench generator at its documented university counts, seeded.
- **Engines.** Sparkles' materialization against Jena's OWL rule reasoner. Query times
  over the materialized data on all five engines, as in §3.3.
- **Purpose.** It measures reasoning cost, the input to F16 and F17.

### 3.5 GeoSPARQL

- **Compliance.** `scripts/geosparql-benchmark.sh` gains `--engines`, and runs the
  benchmark against Jena's GeoSPARQL Fuseki and against any engine in the matrix whose
  documentation claims GeoSPARQL functions. Scores are per requirement, as in
  BENCHMARKS.md today. The benchmark stays fetched at run time behind
  `SPARKLES_ALLOW_GPL_BENCHMARK=1`, since it is GPL-2.0, and none of it is committed.
- **Performance.** The queries of `scripts/gen-geo.py` run on Sparkles with its spatial
  index, Jena GeoSPARQL Fuseki with its spatial index, and QLever's spatial joins where
  its syntax can express the query. A query an engine cannot express is marked, not
  rewritten into a different query.

### 3.6 LDBC SNB Interactive and BI

- **Data.** The LDBC SNB Datagen (Apache-2.0) at SF1 and SF10, and SF100 in Phase 4,
  pinned by release and checksum. Datagen writes CSV. A checked-in mapping
  (`scripts/bench-ldbc/mapping/`) turns it into RDF with `sparkles csv` and CSVW
  metadata ([C05](C05-tabular-imports.md)). The mapping uses one IRI per entity, one
  predicate per property, and RDF 1.2 reifiers for the creation dates of `knows` and
  `likes` edges, as F01 §2.4 reads relationship properties.
- **Queries.** SPARQL versions of the Interactive complex reads (IC1 to IC14), short
  reads (IS1 to IS7) and updates (IU1 to IU8), and of the BI queries and their
  insert and delete batches, written for this repository from the specification's
  descriptions. Shortest-path queries (IC13, IC14 and the BI path queries) use
  `SERVICE path:search` (F07). Each query file states which choke points of the
  specification it exercises. Once F01 lands, the Cypher versions run too, and the
  difference between the two is reported.
- **Engines.** Sparkles, Jena, QLever, Oxigraph and Fluree on the SPARQL texts. Property
  graph engines on their own Cypher texts, where the license allows a local run and a
  published comparison (§4): Neo4j Community Edition, Memgraph and Kùzu are the
  candidates. Each answer is checked against the LDBC validation parameters and expected
  results shipped with the driver where they exist for the scale factor.
- **Metrics.** For Interactive, the throughput the driver sustains at a fixed time
  compression ratio and the latency per query type. For BI, the power test (each query
  alone) and the throughput test, with the per-query times.
- **Labelling.** LDBC's fair-use rules reserve the benchmark's name for audited results.
  Published figures are labelled as runs of workloads derived from LDBC SNB, with the
  scale factor and the deviations listed.

### 3.7 LDBC Graphalytics

- **Workload.** BFS, PageRank, weakly connected components, community detection by
  label propagation, local clustering coefficient and single-source shortest paths, on
  the Graphalytics datasets that fit the host.
- **Precondition.** Sparkles answers these through the graph-algorithm library of F14,
  called by `SERVICE`. The suite starts with F14's Phase 1. Until then the report says
  that the workload is not supported.
- **Validation.** Outputs are compared with the reference outputs the benchmark ships,
  with its tolerance for PageRank and the clustering coefficient.
- **Engines.** The property-graph engines of §3.6 that ship these algorithms in their
  free editions, under the same license rule.

### 3.8 Wikidata query-log replay

- **Data.** A Wikidata "truthy" N-Triples dump of a fixed date, pinned by URL and
  checksum in `scripts/bench-wikidata/dump.tsv`, at full size (several billion triples)
  and at a subject-hash sample of about 1B triples made the way `bench-billion.sh`
  samples DBpedia. This is the run above 1.24 billion triples.
- **Queries.** The published Wikidata SPARQL query logs (CC0), organic queries only. A
  fixed-seed sample of 10,000 queries is stratified by the log's query shapes. The
  sample is checked in as a list of log line ids, with the script that extracts them.
  Queries that use `SERVICE wikibase:label`, `wikibase:mwapi` or other Blazegraph-specific
  services are rewritten only where a standard equivalent exists (the label service as
  `OPTIONAL` label patterns with a language order). Otherwise they are excluded, and the
  exclusions are counted by reason.
- **Engines.** Sparkles and QLever at full size. Jena, Oxigraph and Fluree at the 1B
  sample where they load it within the host's limits.
- **Metrics.** The share of queries answered within 60 s, the median and p95 latency
  over the queries every engine answered, answer agreement, and the loss table.

### 3.9 Sustained writes with compaction

- **Workload.** One hour of a mixed load per engine on the 10.5M and DBpedia 50M stores,
  and one four-hour run of Sparkles on the 10.5M store: 16
  readers running a rotating set of suite queries and one to four writers committing a
  mix of single-triple and 100-triple changes generated by `scripts/bench-writes.py`
  with a fixed seed. Automatic compaction (C13) stays at its defaults.
- **Engines.** The five of `bench.sh`, each with its documented maintenance: Oxigraph's
  RocksDB compaction runs as configured, TDB2 runs `tdb2.tdbcompact` on its documented
  schedule if the run requires it, QLever keeps updates in memory (§5.1).
- **Metrics.** Per minute: committed writes, read and write p50 and p99, RSS, disk use,
  and Sparkles' compaction events (start, kind, duration, writer lock time). At the end:
  the state checked against the expected final state, after a SIGKILL and a restart, and
  after a normal stop and a restart.

### 3.10 Vector search in the manner of ANN-Benchmarks

- **Data.** Two ANN-Benchmarks datasets with their ground truth (one Euclidean, one
  angular), and a set of 384-dimension sentence embeddings, at 1M vectors. Each loads as
  `spk:vector` literals as `scripts/bench-vector.sh` does now.
- **Measurement.** For each index setting, recall@10 against the ground truth and
  queries per second with one and 16 clients, plotted as a recall–throughput curve, plus
  build time, index size and peak RSS. HTTP and in-process numbers are kept apart: the
  Sparkles in-process number goes through the Rust API, so that it compares with
  libraries.
- **Engines.** Sparkles' HNSW index; USearch directly (the library F04 §8 recommends),
  as the bound on what the index could reach; a vector database that runs locally under
  a permissive license (Qdrant is the candidate); and pgvector. A hybrid query (a vector
  top-k joined to a structural filter) is run on the engines that can express it.

## 4. Engines and licenses

| Engine | License | Source in the harness | Suites |
|---|---|---|---|
| Sparkles | The repository's | The build under test | All |
| Apache Jena TDB2 and Fuseki, GeoSPARQL Fuseki | Apache-2.0 | nixpkgs, as today | All RDF suites, GeoSPARQL |
| QLever | Apache-2.0 | nixpkgs, as today | All RDF suites |
| Oxigraph | MIT or Apache-2.0 | nixpkgs, as today | All RDF suites |
| Fluree | BUSL-1.1 | The checksum-verified release binary, as today | All RDF suites |
| Neo4j Community Edition | GPL-3.0 | Release archive pinned by checksum, run as a separate process | LDBC SNB, Graphalytics |
| Memgraph | Source-available; its terms are checked before Phase 3 | Release package pinned by checksum | LDBC SNB, Graphalytics |
| Kùzu | MIT | Release binary pinned by checksum, while a maintained release exists | LDBC SNB, Graphalytics |
| USearch | Apache-2.0 | Python package pinned by version | Vectors |
| Qdrant | Apache-2.0 | Release binary pinned by checksum | Vectors |
| pgvector | PostgreSQL License | nixpkgs | Vectors |
| Nemo | Apache-2.0 or MIT | Release binary pinned by checksum | OWL 2 RL materialization on LUBM, OWL2Bench and the W3C OWL 2 RL test cases |

Rules:

1. Other engines are run as separate binaries. Their source code is never read for this
   work, vendored or linked. A GPL-licensed engine or benchmark is fetched only when
   `SPARKLES_ALLOW_GPL_BENCHMARK=1` is set, as `geosparql-benchmark.sh` does today.
2. An engine whose license or terms forbid publishing benchmark results is not run.
   Commercial editions (Neo4j Enterprise, GraphDB, Stardog, RDFox, Virtuoso's commercial
   edition) are out of scope unless their terms allow it and a free license for the run
   exists. The license check is recorded in the run manifest (§6). Comparisons with
   Virtuoso Open Source and GraphDB Free, and with Blazegraph at low priority, are
   outside the design of this spec. Comparisons with RDFox and Stardog are outside it as
   well, and they wait for a check of their licenses for benchmark-publication clauses,
   with the measurement kept private when publication is forbidden. [ROADMAP](../ROADMAP.md)
   item 452 plans all of these in this spec's Roadmap follow-ups.
3. Each engine's configuration file or command line is checked in with the suite, and
   every setting that differs from the engine's default is justified in a comment that
   cites the engine's documentation.

## 5. Fairness rules

These extend [BENCHMARKS.md § Setup](../benchmarks/reference/README.md#setup).

### 5.1 Durability parity

Sparkles acknowledges a write after its WAL record and new terms are synchronized.
Oxigraph writes its RocksDB WAL without synchronizing it, QLever keeps updates in
memory, and TDB2 synchronizes. Every write table carries a *durability* column with one
of `synced`, `written` (in the OS cache) or `memory`, taken from each engine's
documentation. The long write run checks the class from the device counters. Before each
run it records the writes of the device that holds the store and the flushes of the disks
under it for 60 seconds with the server idle, and it reports the run's counts net of that
rate, per committed write request. With one writer, an engine that synchronizes each commit
makes at least one device write per commit beyond the idle rate, and an engine that leaves
its log in the OS cache makes far fewer. The flushes alone do not decide the class, because
a write with forced unit access, such as an `O_DIRECT` and `O_DSYNC` write, is durable
without a flush. With several writers, group commit lets concurrent commits share one write,
so a `synced` engine may show fewer than one write per commit, and the ratio is read only
from a single-writer run. Rankings of write throughput and
latency are made within a durability class. A comparison across classes is printed, but
it is not counted as a loss or a win in the summary, and the loss table names the class.

Sparkles is never run with synchronization off for a published table.

### 5.2 Warm and cold

- *Warm*: the engine has answered every query of the suite once, and the timed runs
  follow warm-ups, as today.
- *Cold*: the server is stopped, its files are evicted from the page cache with
  `POSIX_FADV_DONTNEED` on an isolated store copy, and it is started again before each
  sample, as `bench-regressions.py --cold` does. The time to ready is reported apart.
- *Device state*: cold runs at DBpedia scale and above run after `fstrim`, with the trim
  age and free space recorded, as `bench-billion.sh` does.

### 5.3 Caches and memory

- No result cache for any engine, as today. Block caches and page caches stay at their
  defaults, and the Sparkles block cache size is recorded.
- Every engine runs in a systemd scope with the same memory limit and no swap
  (`SERVER_MEM_MAX`). The limit is part of the record.
- Each engine runs alone. The client is pinned to a CPU the servers do not use.

### 5.4 Queries

- The query texts are the same for every SPARQL engine. A dialect change that an engine
  needs (for example a QLever spatial `SERVICE` or a Fluree setting) lives in a separate
  file per engine with a comment, and the answers must still agree.
- No engine-specific rewriting that changes the algorithm, such as adding a hint that
  only one engine understands, unless every engine gets its own equivalent hint.
- Answers are checked first with `scripts/bench-answers.py`. An engine whose answer
  differs from the majority is marked and not ranked, as today. A majority mismatch is an unresolved disagreement, not a correctness oracle. Independent
  data oracles take precedence when they accept a legal answer difference.

### 5.5 Failures and timeouts

A timeout, a crash or an out-of-memory kill is a result. It is printed in the table,
counted in the summary, and never replaced by a rerun with other settings unless the
rerun is reported too.

## 6. Pinning and the run manifest

- **Generators.** A generator built from source gets a Nix derivation next to its
  script, pinned by checksum, with patches that make its output a function of its
  inputs, in the pattern of `scripts/bench-watdiv/watdiv.nix` (fixed seeds, fixed dates,
  pinned word lists). A Java generator (BSBM, the LDBC driver) is pinned by its release
  jar's checksum and run on the JDK from `flake.lock`.
- **Data.** Downloaded data is listed in a TSV of URL, size and SHA-256, like
  `scripts/bench-billion/dbpedia-2022.12.tsv`. Generated data records its generator
  hash, parameters and the SHA-256 of its normalized N-Triples.
- **Licenses.** Each pin records the generator's and data's license. A generator or
  query set without a license, or with one that forbids redistribution, is fetched at
  run time and never committed. The DBpedia SPARQL Benchmark templates are already
  handled this way: the templates are not copied.
- **Manifest.** Each run writes `manifest.json`: the Sparkles commit and binary
  SHA-256, every engine's version and binary hash, the host (CPU, RAM, disk model,
  kernel, file system, mount options), the memory limit, the CPU pinning, the data
  hashes, the start and end times, and the license check of §4.

## 7. The result record

Every suite writes one JSON file per run in the same shape, which
`scripts/bench-record.py` (new) builds from the harness's own outputs:

```json
{
  "record": 1,
  "suite": "bsbm-explore",
  "scale": "10m",
  "manifest": { "sparkles": { "commit": "…", "sha256": "…" }, "host": "forge", "…": "…" },
  "settings": { "warmup": 2, "runs": 10, "timer": "hyperfine+curl", "resultCache": false },
  "results": [
    {
      "engine": "sparkles",
      "query": "q05",
      "mode": "warm",
      "clients": 1,
      "durability": null,
      "samples_ms": [12.1, 12.4, 11.9],
      "median_ms": 12.1,
      "p95_ms": 12.4,
      "answer": { "rows": 10, "hash": "…", "agrees": true },
      "status": "ok"
    }
  ],
  "memory": { "sparkles": { "rss_after_mib": 412, "peak_mib": 600, "cache_mib": 64 } }
}
```

`status` is `ok`, `timeout`, `error`, `oom`, `answer-disagreement` or `wrong-answer`. Throughput results use
`qps` or `qmph` in place of the sample list. Long runs (§3.9) write a time series as
`series` with one entry per minute.

Published records go to `docs/benchmarks/<date>-<suite>-<host>.json`, compressed with
zstd when larger than 1 MiB. The existing 2026-10-04 record stays as it is. The
Markdown tables in BENCHMARKS.md are produced from the records by
`scripts/bench-summary.py` and its successors, so every published figure has a record
behind it.

## 8. Refresh protocol

A *head* is the commit at which a refresh starts. A refresh has three levels.

| Level | When | What | Where |
|---|---|---|---|
| A/B | A change that touches the executor, the store or the writer | `bench:remote --executor boat:bx_ID` against the change's base, plus `bench-regressions.py` on forge for cold paths | A Boat worker, forge |
| Standard | Every two weeks, and before BENCHMARKS.md is edited | The synthetic suite (all modes), WatDiv, full-text, BSBM, SP²Bench, LUBM(100), the GeoSPARQL comparison and vectors | forge |
| Full | Every quarter, and when a roadmap item from Tier 2 or 3 lands | Everything, including DBpedia full, Wikidata, LDBC SF10, LUBM(1000), OWL2Bench and the four-hour write runs | forge and the large host |

Rules:

1. A refresh runs every engine at the head, not only Sparkles. A competitor's figures
   may be reused from an earlier run only when its version and the host are unchanged,
   and the record says so.
2. Competitor versions are updated at the start of a full refresh to the latest release
   in nixpkgs or upstream, and the change is listed.
3. BENCHMARKS.md is updated from the records of one refresh, with the measurement
   window in its context table, as now.
4. A loss found in a refresh goes into "Known tradeoffs" in the same change, with
   a link to the roadmap item or spec that addresses it, or a statement that none does.

## 9. Regression tracking

`scripts/bench-regressions.py` becomes the comparison tool for records:

```sh
scripts/bench-regressions.py compare docs/benchmarks/2026-11-01-bsbm-explore-forge.json \
    docs/benchmarks/2026-11-15-bsbm-explore-forge.json
```

It pairs results by suite, scale, engine, query, mode and clients, and prints the ratio
of medians and whether the sample ranges overlap. A Sparkles query is a *regression*
when its median is more than 10% slower (the tie threshold of BENCHMARKS.md) and the
ranges do not overlap, or more than 5% slower in two consecutive refreshes. A
regression blocks the BENCHMARKS.md update until it is explained in the change or
fixed. A changed answer hash is always reported, whatever the timing.

The existing measurement modes stay: the warm and cold store-copy mode, the CPU pinning
and the memory cap.

## 10. Hardware matrix

| Host | Purpose | Notes |
|---|---|---|
| `forge` (Intel Core i5-13500, 16 GiB, NVMe) | Standard and full refreshes up to DBpedia | The current reference machine |
| `atlas` (the same CPU) | Bindings | As today |
| A large host, at least 128 GiB of RAM and 4 TB of NVMe | Wikidata at full size, LDBC SF100, data larger than RAM by design | Rented by the hour for full refreshes |
| An admitted Boat worker | A/B checks | Its noise limits it to changes of about 10% or more (BENCHMARKING.md) |
| An aarch64 server | The standard suites on ARM | The bindings already build for aarch64 |
| Network block storage | Cold reads on cloud disks, where latency per read is higher than NVMe | The same suite, cold mode only |

Each published table names its host. Figures from different hosts are never placed in
one ranking.

## 11. Architecture

- `scripts/bench-lib.sh` gains engine entries for the property-graph engines and the
  vector engines, with the same start, stop, ready and RSS functions.
- New directories: `scripts/bench-bsbm/`, `scripts/bench-sp2b/`, `scripts/bench-lubm/`,
  `scripts/bench-owl2bench/`, `scripts/bench-ldbc/`, `scripts/bench-graphalytics/`,
  `scripts/bench-wikidata/`, `scripts/bench-longwrite/` and
  `scripts/bench-ann/`, each with its pins (`*.nix` or `*.tsv`), queries or query-list
  extractors, and a `summary.py` if the suite's metrics differ from per-query times.
- `scripts/bench-record.py` (new) converts a results directory into the record of §7.
  `scripts/bench-regressions.py` gains the `compare` subcommand of §9 and keeps its
  current store-copy mode.
- `mise.toml` gains `bench:<suite>` tasks next to the existing ones.
- `docs/BENCHMARKING.md` documents each harness. `docs/BENCHMARKS.md` gains a section
  per suite and keeps its summary, loss table and methodology.
- No engine code changes are part of this spec. A suite that exposes a missing feature
  or a defect files it against the owning spec.

## 12. Phases

| Phase | Content | Cost | Gate |
|---|---|---|---|
| 1 | The record (§7), the manifest (§6), `bench-record.py`, `compare`, the refresh protocol; BSBM Explore and BI, SP²Bench, LUBM(100); a standard refresh of every existing suite at the head | M | A1–A5 |
| 2 | GeoSPARQL compliance and performance against other engines; vectors (§3.10); OWL2Bench; LUBM(1000); one-hour write runs per engine and one four-hour Sparkles run; the aarch64 host | M | A6–A9 |
| 3 | LDBC SNB Interactive and BI at SF1 and SF10; the Wikidata replay at the 1B sample and at full size on the large host | L | A10–A12 |
| 4 | Graphalytics after F14; LDBC SF100; network block storage; Cypher texts after F01 | M | A13 |

## 13. Acceptance examples

- **A1 — Reproducible generator.** Two runs of `mise run bench:bsbm 10m` on different
  days produce data with the same SHA-256 and the same query parameters.
- **A2 — Answer checks first.** In BSBM and SP²Bench, every engine's answer to every
  query is fingerprinted before timing. A deliberately wrong engine answer (a test
  fixture) is marked and not ranked.
- **A3 — One record per run.** `bench-record.py` turns each of the existing harnesses'
  result directories (synthetic suite, WatDiv, DBpedia, full-text) into a record that
  validates against the schema, and `bench-summary.py` regenerates the current
  BENCHMARKS.md tables from those records without a numeric change.
- **A4 — Regression found.** Comparing a record with a copy in which one Sparkles median
  is 15% higher and its range does not overlap reports exactly that query as a
  regression. A changed answer hash is reported as such.
- **A5 — Refresh at a head.** A standard refresh at one commit produces records for
  every suite in its row of §8, a manifest naming that commit, and a BENCHMARKS.md diff
  whose figures all come from those records.
- **A6 — Durability classes.** The long write run's tables put Sparkles and TDB2 in the
  `synced` class and Oxigraph in `written`. A single-writer run confirms it by the device
  writes per commit net of the idle baseline (§5.1), at least one for the `synced` engines
  and well below one for Oxigraph, with the flushes reported beside them. The summary does
  not rank across classes.
- **A7 — GeoSPARQL comparison.** The compliance benchmark runs against Sparkles and Jena
  GeoSPARQL Fuseki from one command, gated by `SPARKLES_ALLOW_GPL_BENCHMARK=1`, and
  reports per-requirement scores for both.
- **A8 — Vector curve.** The ANN run produces recall@10 and queries per second for at
  least five `ef` settings per engine on two datasets, with ground truth from the
  dataset, not from Sparkles' exact search.
- **A9 — Long run.** The four-hour run records one point per minute for every metric of
  §3.9, the compactions that ran, and a final state check and reopen that pass.
- **A10 — LDBC labelling.** The SNB report states the scale factor, that the run is not
  audited, and every deviation from the specification.
- **A11 — Wikidata exclusions.** The replay reports how many log queries were sampled,
  rewritten and excluded, by reason, and the share answered within 60 s per engine.
- **A12 — Above 1.24B.** A load and the replay of the full Wikidata truthy dump on the
  large host complete for Sparkles and QLever, with load time, peak RSS and index size.
- **A13 — Graphalytics validation.** Sparkles' outputs for BFS, WCC and PageRank on one
  Graphalytics dataset validate against the reference outputs.

## 14. Testing and measurement

- The harness scripts are checked by `shellcheck` and run in CI in an `ANSWERS_ONLY`
  smoke mode at the smallest scale for Sparkles alone, so a broken script is found before
  a refresh. The smoke mode times nothing. It leaves out every suite whose benchmark or
  engine is GPL-licensed: `scripts/geosparql-benchmark.sh` refuses to fetch the
  GeoSPARQL Compliance Benchmark without `SPARKLES_ALLOW_GPL_BENCHMARK=1`, and CI never
  sets it.
- `bench-record.py` and `compare` have unit tests on fixture result directories.
- Each suite's first published run includes a control: two runs of the same Sparkles
  binary, compared with `compare`, to measure the noise floor on that host. The noise
  floor is printed next to the suite's tables.

## 15. Rejected alternatives

- **Reusing third-party harness code from GPL projects.** Not done. Designs are taken
  from the benchmark papers and specifications, and the scripts are written here.
- **Publishing only Sparkles-favourable suites.** Every suite in §3 is published with
  its losses, under the same 10% rule.
- **Disabling Sparkles' WAL synchronization for write comparisons.** Durability is part
  of the product's contract. §5.1 separates the classes instead.
- **Normalizing every engine to one cache size.** Engines size caches differently and
  some have none. Defaults are kept, recorded, and the memory used is reported next to
  the speed, as BENCHMARKS.md does today.
- **One aggregate score.** A geometric mean over unlike suites hides losses. Each suite
  reports its own metrics, and the summary lists wins and losses per suite.
- **A hosted benchmarking service.** JSON records in the repository suffice and keep the
  history reviewable. This spec keeps that design, and [ROADMAP](../ROADMAP.md) item 452
  plans continuous per-PR benchmarking and a hosted dashboard in this spec's Roadmap
  follow-ups.

## 16. Open questions

1. Whether BSBM's generator and test driver, SP²Bench's generator and OWL2Bench's
   generator have licenses that allow committing their query texts, or whether they are
   fetched at run time like the GeoSPARQL benchmark.
2. Whether Memgraph's current license terms allow publishing comparative results.
3. Which large host to rent, and whether the full refresh runs there every quarter or
   only for Wikidata and SF100.
4. Whether the Wikidata label-service rewrite counts as a dialect change (§5.4) or as an
   exclusion.
5. Whether to add WatDiv's stress-testing mode, which BENCHMARKS.md lists as not run, to
   Phase 1 or leave it after BSBM and SP²Bench.

## 17. Sources

- C. Bizer and A. Schultz, "The Berlin SPARQL Benchmark", International Journal on
  Semantic Web and Information Systems 5(2), 2009.
- M. Schmidt, T. Hornung, G. Lausen and C. Pinkel, "SP²Bench: A SPARQL Performance
  Benchmark", ICDE 2009.
- Y. Guo, Z. Pan and J. Heflin, "LUBM: A benchmark for OWL knowledge base systems",
  Journal of Web Semantics 3(2–3), 2005.
- G. Singh, S. Bhatia and R. Mutharaju, "OWL2Bench: A Benchmark for OWL 2 Reasoners",
  ISWC 2020.
- O. Erling et al., "The LDBC Social Network Benchmark: Interactive Workload", SIGMOD
  2015, and G. Szárnyas et al., "The LDBC Social Network Benchmark: Business
  Intelligence Workload", PVLDB 16(4), 2022, with the LDBC SNB specification and the
  LDBC fair-use policies.
- A. Iosup et al., "LDBC Graphalytics: A Benchmark for Large-Scale Graph Analysis on
  Parallel and Distributed Platforms", PVLDB 9(13), 2016.
- S. Malyshev, M. Krötzsch, L. González, J. Gonsior and A. Bielefeldt, "Getting the Most
  out of Wikidata: Semantic Technology Usage in Wikipedia's Knowledge Graph", ISWC 2018,
  for the query logs.
- M. Jovanovik, T. Homburg and M. Spasić, "A GeoSPARQL Compliance Benchmark", ISPRS
  International Journal of Geo-Information 10(7), 2021.
- M. Aumüller, E. Bernhardsson and A. Faithfull, "ANN-Benchmarks: A Benchmarking Tool
  for Approximate Nearest Neighbor Algorithms", Information Systems 87, 2020.
- G. Aluç, O. Hartig, M. T. Özsu and K. Daudjee, "Diversified Stress Testing of RDF Data
  Management Systems", ISWC 2014, for WatDiv.
- The public documentation of QLever, Oxigraph, Apache Jena (TDB2, Fuseki, GeoSPARQL),
  Fluree, Neo4j, Memgraph, Kùzu, USearch, Qdrant and pgvector, for their settings and
  licenses.
- The Sparkles benchmark scripts and documents named above, and the specs C05, C08,
  C13, F01, F03, F04, F07, F14, G01 and X05.

## Provenance

This record preserves design sources, licensing and adoption decisions at the
stages recorded below. Delivery statements in the record are historical. Current
capabilities and remaining work are described by the spec status and Outcome.

- **Spec:** [`X06-benchmark-coverage.md`](X06-benchmark-coverage.md), written on
  2026-10-12 independently from:
  - Bizer and Schultz, "The Berlin SPARQL Benchmark" (IJSWIS, 2009); Schmidt et al.,
    "SP²Bench" (ICDE 2009); Guo, Pan and Heflin, "LUBM" (Journal of Web Semantics, 2005);
    Singh, Bhatia and Mutharaju, "OWL2Bench" (ISWC 2020);
  - Erling et al., "The LDBC Social Network Benchmark: Interactive Workload" (SIGMOD
    2015), Szárnyas et al., "… Business Intelligence Workload" (PVLDB 2022), Iosup et
    al., "LDBC Graphalytics" (PVLDB 2016), the LDBC SNB specification and fair-use
    policies;
  - Malyshev et al., "Getting the Most out of Wikidata" (ISWC 2018), for the query logs;
    Jovanovik, Homburg and Spasić, "A GeoSPARQL Compliance Benchmark" (IJGI 2021);
    Aumüller, Bernhardsson and Faithfull, "ANN-Benchmarks" (Information Systems, 2020);
    Aluç et al., "Diversified Stress Testing of RDF Data Management Systems" (ISWC 2014);
  - the public documentation and licenses of QLever, Oxigraph, Apache Jena, Fluree,
    Neo4j, Memgraph, Kùzu, USearch, Qdrant and pgvector. No source code of these
    projects was read;
  - the Sparkles benchmark scripts, BENCHMARKING.md, BENCHMARKS.md and the specs C05,
    C08, C13, F01, F03, F04, F07, F14, G01 and X05.
- **Implementation:** not built. The spec plans no new runtime dependency. Generators,
  data, benchmark query sets and other engines are fetched at run time and pinned by
  checksum, never vendored or linked. GPL-licensed ones (the GeoSPARQL Compliance
  Benchmark, GPL-2.0; Neo4j Community Edition, GPL-3.0) run only with
  `SPARKLES_ALLOW_GPL_BENCHMARK=1`. Fluree stays BUSL-1.1 as today. The licenses of the
  BSBM, SP²Bench and OWL2Bench generators are recorded when they are pinned (spec §16).
- **Rejected** (spec §15):
  - reusing harness code from GPL projects;
  - publishing only favourable suites;
  - disabling Sparkles' WAL synchronization for write comparisons;
  - normalizing every engine to one cache size;
  - one aggregate score;
  - a hosted benchmarking service.

## Outcome

The [functional checks](../benchmarks/recovery/README.md) pair the Demo 2.1
replay with a synthetic Demo 2.4 and a two-dataset recovery test. The installed
F7 release runs and [remaining Demo 2.4 checks](../ROADMAP-DETAILS.md#demo-24-public-health-outbreak-surveillance-wave-f-f8)
remain open. Cell 12 has separate Python and server drivers. Quiet Intel samples
and the comparator runs remain open under items 1 and 452.

Phase 1's tooling is built. The first batch of the standard refresh ran on the reference
host on 2026-10-18 and 2026-10-19, and BENCHMARKS.md has its synthetic, SP²Bench and LUBM
figures. BENCHMARKS.md also includes the BSBM Explore comparison at 10M from
2026-10-19, the isolated full-text queries at 1.05M from 2026-10-20 and BSBM BI at
10M from 2026-10-20 to 2026-10-21, with
versioned records of their samples, answer fingerprints and engine failures. On
2026-10-23 Sparkles was measured again in all of these suites at the settled head
6699f27d, as the settled-head refresh below describes. The rest of the refresh is listed
under "Left for Phase 1".

**Record and manifest.** `scripts/bench-record.py` has four subcommands. `manifest` writes
the run manifest of §6 with the commit of the scripts' checkout, the Sparkles binary's
checksum and its own commit when the caller knows it (`SPARKLES_COMMIT`), every engine's
version, binary checksum and license, the Nix store path of an engine taken from nixpkgs, the host, the memory limit, the client CPU, the data checksums
and the license check. `finish` adds the end time. `build` turns the results directory of
`scripts/bench.sh` or of a suite into the record of §7, and `validate` checks a record
against the shape described in the script's header. The record also carries the load
numbers and the memory readings, and the LUBM record carries the materialization costs
under `inference`. `build --pool-instances` merges query instances named `<template>-<i>`
into one result per template, with the samples pooled. The agreement of an answer is judged
against the majority of the engines that answered, as in `bench-summary.py`, and a result
that disagrees is recorded as `answer-disagreement` unless an independent data oracle applies. An intentionally unchecked DESCRIBE answer has
no fingerprint in the record and does not vote for the majority. The collector no
longer treats matching unchecked markers as proof of agreement. The durability class of §5.1 is filled in for
update results only, and no suite has a long write run yet.

**Comparison.** `scripts/bench-regressions.py compare` takes two or more records, pairs
results by suite, scale, engine, query, mode and clients, and applies the rules of §9 to the
compared engine. It reports a regression when the median is more than 10% slower and the
sample ranges are disjoint, or more than 5% slower in two consecutive comparisons of a
chain. It also reports a changed answer hash and a result that stopped being `ok`, and it
exits with status 1 when it reports anything. The old store-copy mode is unchanged. Unit
tests for both tools run in `mise run test:bench-scripts`, which is part of `mise run ci`.
They cover A4 on fixture records and the marking of a wrong answer from A2.

**Suites.** `scripts/bench-suite-lib.sh` is the common run of the three suites. It loads one
N-Triples file into the selected engines, serves them, checks every answer, times each query
with hyperfine, optionally measures cold restarts, and writes the manifest, the record and
`summary.md`. The timed server of each engine first answers every selected query once, so
it is as warm as the one that was checked, and then each engine's queries and query mixes
run with no other server up. To share this code with the existing harness, the load, the server start-up,
the answer check and the cold mode moved from `scripts/bench.sh` into `scripts/bench-lib.sh`.
`bench.sh` was checked afterwards in its default and cold modes. `bench-answers.py` now
also fingerprints ASK, CONSTRUCT and DESCRIBE results. A CONSTRUCT or DESCRIBE answer is a
set of triples compared by term identity before the value digest normalizes the terms, so
`1` as an integer and `1.0` as a decimal stay two triples. An `order` digest is recorded only
for ORDER BY columns whose order SPARQL defines, and rows that tie at a LIMIT or OFFSET
boundary are compared by their key values only when a second request shows that the tie
crosses the cut. `bench-lib.sh` picks the Accept type of a
timed request from the query form. `nixbin` now builds engines from the nixpkgs
revision in `flake.lock`, so engine versions follow the repository and the manifest records
them. This can change the Jena, QLever and Oxigraph versions of an existing harness run
compared with the older registry lookup.

* *SP²Bench* (`scripts/bench-sp2b.sh`). The generator is built from the checksum-pinned v1.01
  release by `scripts/bench-sp2b/sp2b.nix` as a 64-bit binary. Two runs of the same size gave
  the same file. The 17 queries come from the same release. All five engines loaded the 50k
  document and agreed on the first queries, and the Sparkles-only smoke run completed.
* *LUBM* (`scripts/bench-lubm.sh`). The generator and ontology are downloaded at run time
  against `scripts/bench-lubm/pins.tsv` because they carry no license text. The queries are
  written out from the paper in `scripts/bench-lubm/queries.txt`. Two generations of
  LUBM(1) in different directories gave the same N-Triples file. That needed two
  normalizations after conversion. The two header triples that name each generated file by
  its local path are dropped, and the ontology's blank nodes are relabeled in order of
  appearance. The data has 103,380 triples with the ontology, and `sparkles infer` derives
  43,557 triples with the `rdfs` profile and 84,748 with `owl-rl`. Query 13 returns one row
  at LUBM(1), and a direct query
  over the generated data confirms that only one person has a degree from University0. The
  answers have not been compared with published reference counts, because the scripts use the
  majority of the engines as the reference. Jena's reasoners are not run. Fluree's public
  documentation describes query-time reasoning, which the script does not enable, so Fluree
  answers over the same materialized file as the other engines. Timing it with its own
  reasoning on is not done.
* *BSBM* (`scripts/bench-bsbm.sh`). The GPL-3.0 tools run as separate processes and are
  fetched only with `SPARKLES_ALLOW_GPL_BENCHMARK=1`. Generation is deterministic. The
  test driver's own query mixes are recorded through a stub endpoint
  (`scripts/bench-bsbm/instantiate.py`) to get the query instances for the answer check and
  the per-template timings, and the driver itself measures query mixes per hour with 1, 4
  and 16 clients. The Explore and BI use cases both instantiate. The Explore and Update mix
  is not built. The scale labels follow BSBM's published dataset sizes, which are 2,785
  products for 1m, 28,480 for 10m and 284,826 for 100m, and the manifest records the triple
  count that was generated. At 1m the generator gives 1,000,312 triples, against 1,000,313
  in the V2.0 specification. The query mix check compares only runs in which the driver
  succeeded, gives each engine one vote, and does not compare runs with different mix
  counts.

**Smoke runs.** SP²Bench at 50k, LUBM(1) and BSBM with 2000 products ran end to end with
Sparkles alone on a development machine. SP²Bench at 50k also ran with all five engines,
with a 20 second request timeout, on a machine that was compiling at the same time, so its
times mean nothing. The run showed what the harness is for. Oxigraph and QLever returned
other answers than the majority for several queries (q4, q5a, q5b, q6 and q8) and were
marked and left out of the ranking, and Jena, Fluree and Oxigraph timed out on some
queries and were recorded as `timeout`.

The Oxigraph disagreements came from the harness. `oxigraph load --file` parses N-Triples
in parallel chunks and splits a blank node label that occurs in two chunks into two nodes,
so it held 4,727 blank nodes for SP²Bench at 50k triples instead of 4,198, and 109,384
instead of 86,870 at 1M. The harness now loads Oxigraph from standard input with
`--format nt`, which keeps the labels whole and takes about 3x as long to load at 1M
(6.6 s against 2.3 s). With that load Sparkles, Oxigraph and QLever agree on q4, q5a, q5b
and q6. QLever still differs on q6 (1,959 rows against 1,769) and q8 (0 rows against 264),
which looks like the engine's own behavior. The synthetic data and WatDiv contain no blank
nodes, and the DBpedia load already read standard input, so no published Oxigraph result
needs a rerun. Sparkles was slow on q5a and q12a at this size, which a run on the
reference host should confirm before it is listed under "Known tradeoffs".

**Phase 2 tooling.** Built on 2026-10-18 under roadmap item 1, with no published figures
yet.

* *Materialization.* The LUBM and OWL2Bench drivers share `suite_infer` and `jena_reason`
  in `scripts/bench-suite-lib.sh`. Each materialization records, beside its time, peak RSS
  and derived triples, the reasoner's own peak heap estimate and thread count from
  `sparkles infer --status`, and the SHA-256 of the sorted derived triples, which are what
  F16's acceptance run A1 compares between the head and the commit before F16's Phase 1.
  `INFER_PROFILES` limits the materializations, which LUBM(1000) needs for disk space.
  Jena's rule reasoners (`rdfs`, `owl-micro`, `owl-mini`, `owl`) run through `sparql` over
  an inference model of an in-memory copy of the data, with the start of the JVM and the
  parse measured apart, within a time and heap limit. A run that hits a limit is recorded
  with its status. On LUBM(1) the `rdfs` profile derives 43,557 triples with a peak heap
  estimate of 11 MiB.
* *OWL2Bench* (`scripts/bench-owl2bench.sh`). The generator and the TBoxes are Apache-2.0
  and the queries CC-BY-4.0, so open question 1 is settled for OWL2Bench, and both are
  still fetched at run time. The current release jar of the generator, from July 2026,
  writes its ABox in the namespace `https://kracr.iiitd.edu.in/OWL2Bench#` while the TBoxes
  use `http://benchmark/OWL2Bench#`, so no TBox axiom applies to its data. The script pins
  the jar of 2020 that made the paper's datasets, runs it on Java 8 from nixpkgs, and refuses
  data in the other namespace. Two generations of one university gave the same file of
  54,815 triples. The 18 queries whose profile list contains RL run over the `owl-rl`
  materialization. At one university Sparkles derived 1,399,968 triples in 5 to 6 seconds
  with a peak heap estimate of 499 MiB on a loaded development machine. Of these, 1,311,932
  are `hasSameHomeTownWith`, a symmetric and transitive property whose closure is a clique
  per home town. All five engines loaded the materialized file and agreed on every query.
  Jena's `rdfs` reasoner finished in about a second, and its OWL Micro reasoner did not
  finish within 28 minutes on the same data. Queries q5, q9, q13 and q14 return no rows on
  every engine, because the RL TBox does not define the classes or values they ask for.
* *Long writes* (`scripts/bench-longwrite.sh`, `scripts/bench-longwrite/longrun.py`). The
  writers generate their own triples with a fixed seed rather than through
  `scripts/bench-writes.py`, so that the expected final state follows from the
  acknowledged requests of each writer. The harness records the per-minute series of §3.9,
  Sparkles' compaction events and counters, the device writes per write request and the
  disk flushes per write request, and the state checks at the end of the run, after a
  SIGKILL and after a normal restart. The record gets the mode `longrun`, which needs
  record version 2, and `compare` refuses versions it does not know. The kernel counts
  flushes only on whole disks. On the development machine 500 `fdatasync` calls on a file of
  an LVM volume gave 500 flushes on the NVMe disk and none on its partition or on the
  device-mapper nodes, so the harness maps the store's device to the disks under it and
  counts their flushes. An earlier version read the wrong field of `/proc/diskstats` on the
  device-mapper node and reported one flush for the 500 calls, and that figure is
  withdrawn. Flushes alone do not confirm the `synced` class for A6, because a write with
  forced unit access is durable without one. Sparkles writes its log with `O_DIRECT` and
  `O_DSYNC`, and in a one-minute smoke run it made 1.6 device writes but 0.03 disk flushes
  per commit. A6 and §5.1 therefore read the class from the device writes per commit net
  of a 60-second idle baseline, in a single-writer run, with the flushes beside them. The
  smoke figures below are gross counts on a busy laptop, and Jena's 107 writes per commit
  are mostly other processes' I/O divided by its low commit rate. A two-minute
  Sparkles smoke run on 210,509 triples with 4 readers and 2 writers committed 121,585
  write requests (6.1 million triples written), ran 3 automatic compactions, and passed the
  state check before and after the restart. Its store grew from 16 MiB to 557 MiB with
  39,330 live triples of the writers. In a shorter repeat, 90% of the store was the change
  log under `changes/`, which keeps the commits for point-in-time reads, so the long runs
  report the disk use with that history kept at its default. The user set the published
  runs at one hour per engine, plus one four-hour run of Sparkles on the 10.5M store, and
  approved BSBM with `SPARKLES_ALLOW_GPL_BENCHMARK=1`.
* The review of 2026-10-18 led to these changes in the long write harness. The workers
  die with the load generator, back off after errors and bound the writes they hold as
  uncertain. The generator runs in its own session under a time limit, and `stop` in
  `scripts/bench-lib.sh` sends SIGKILL to a server that ignores SIGTERM. A run's status is
  `error` when no write succeeded, more than 1% of the requests failed, the server went
  away, or a synced or written engine lost acknowledged writes after a SIGKILL or a
  restart. The state check reads SPARQL JSON results and rejects malformed values. Disk use
  is the allocated size, read away from the sampling thread. The readers' queries are
  answered on every engine's loaded store before the run, and an engine whose answers
  differ from the majority is not run. `SKIP_QUERIES` in `bench.sh` keeps a query's
  results only when they hold every engine of the run. The materialization digest is
  streamed from the dump through `sort`, and its line count must equal the derived triples
  that `infer` reported.
* A one-minute smoke run of the revised harness on 210,509 triples with 4 readers and 2
  writers ran all five engines. Sparkles, Jena, Fluree and Oxigraph passed the state
  checks at the end of the run, after the SIGKILL and after the restart. Per commit,
  Sparkles made 1.57 device writes and 0.03 disk flushes, Jena 107 and 32, Fluree 9.3 and
  1.0, and Oxigraph 0.03 and 0.00, which puts Oxigraph in the `written` class and the
  other three in `synced`. QLever's RSS reached 27 GiB after about 2,300 write requests
  and the kernel killed it, so its run was recorded as `error`, and the published runs
  set `SERVER_MEM_MAX`.
* `scripts/bench-lib.sh` runs Jena's tools without `JAVA_HOME`, because Jena's scripts
  prefer it to the JDK of the nixpkgs wrapper, and a developer's `JAVA_HOME` may name a JDK
  older than the jars need.

**First refresh batch (2026-10-18 to 2026-10-19).** The batch ran on forge with the release
binary of commit 81478fbe, every engine alone under a 12 GiB memory limit. The harness was
that of commit 81478fbe for the synthetic runs at 1.05M and of commit 77032452 for the
rest. Its records are built with `bench-record.py build` from the result directories.

* The synthetic suite at 1.05M and 10.5M in the default, cold, `updates` and mixed modes,
  SP²Bench at 10M triples and LUBM(100) with the `owl-rl` closure and cold runs completed,
  and BENCHMARKS.md has their figures. Sparkles is fastest on 27 of 28 warm queries at
  1.05M and on all 28 at 10.5M, on 11 of 14 LUBM queries, and on 11 of the 13 SP²Bench
  queries it answers. Its default query memory budget refuses SP²Bench `q4` with 503 and
  `q5a`, `q6` and `q12a` with 507, and it loses `q8` and `q12b` by more than two orders of
  magnitude.
* The 10.5M records failed to build on forge, because `build` took the list in
  `restarts.json` for a query's results. `restarts.json` is now an auxiliary file, and
  the records were built afterwards from the copied results.
* WatDiv and full-text search failed on a QLever build from an unpinned nixpkgs. The
  runners now take the engines from this flake's outputs. The DBpedia slice of 50M
  triples stalled after its load, because `bench-billion.sh` waited for its pressure
  sampler, which is now disowned. These three runs were restarted on 2026-10-19 with the
  harness of commit 0cc691f6 and the same binary and engine packages.
* BSBM Explore at 10M and BI at 10M failed. The test driver asks for DESCRIBE and
  CONSTRUCT results as RDF/XML only, and QLever 0.5.48 answered 406, so its mixes failed.
  The suites' ports from 48300 lie in the kernel's range of ephemeral client ports, and a
  client connection of the driver in TIME-WAIT held Oxigraph's port when its server
  started, so Oxigraph and the following BI run could not bind. On 2026-10-19 the default
  ports moved to 28300 and 28400, a server starts only once its port can be bound, the
  driver's stub takes a free port, an engine that does not start is left out instead of
  ending the run, a server that died before a query or during a driver run is restarted,
  and Explore gains a second mix without its DESCRIBE and CONSTRUCT queries that runs on
  every engine. The byte counts of those two queries are left out of the mix check. The
driver now opens a new connection per request, because on Java's reused connections
QLever's answers waited about 40 ms each for a delayed TCP acknowledgement. A run
  of both use cases with 500 products on a development machine completed on all five
  engines. BENCHMARKING.md describes the mixes. The cold eviction now advises every file
  from one process, which took 0.11 to 0.14 s instead of 31 to 74 s for a Fluree store of
  10,074 files.
* Engine failures seen in the batch are measured results, listed in BENCHMARKS.md. Fuseki
  5.1 fails `knows-reach` with a `StackOverflowError` at both sizes, and in a first attempt
  at 10.5M the failure left TDB2's node table cache locked. Fluree's `optional-chain` at
  10.5M was killed at the memory limit. QLever's and Fluree's servers were killed during
  SP²Bench `q4` in the answer check, which runs all five servers at once.

**Settled-head refresh (2026-10-23).** Roadmap item 1 measured the release binary of
6699f27d on forge in the synthetic suite in all its modes at both scales, SP²Bench at 10M,
LUBM(100), WatDiv at scale 100, the full-text queries at 1.05M, BSBM Explore and BI at 10M
and the DBpedia 50M slice. Sparkles ran alone with the published settings, and the other
engines' results were carried over under rule 1 of §8, since their versions, binaries and
the host were unchanged. `bench-record.py build --reuse ENGINE=MANIFEST` writes such a
record. It refuses a change of host or of an engine's version or checksum, names each
carried-over engine under `manifest.reused` with its run's dates, host and harness, and
marks its results `reused`. The answer checks compared Sparkles' new answers with the
carried-over ones in every suite, and all agreed except where BENCHMARKS.md explains a
difference. The SSD was trimmed before each batch. `sudo -n fstrim` works only from an
operator session whose forwarded agent authorizes sudo, and fails inside a systemd user
unit, so the operator trims before launching. The same holds for `drop_caches`, and the
cold runs evict each engine's files with `posix_fadvise`, which needs no privilege.

The refresh resolved the recorded answer questions. `scripts/bench-bsbm/bi-float-oracle.py`
computes exact means of the float-rounded prices of BSBM BI's q4 and q5 and accepts a value
within the error bound of float summation in any order. With each engine's raw answers,
which `bench-answers.py` now keeps under `ANSWERS_RAW_DIR`, all five engines pass it. On the
DBpedia slice, Jena and Oxigraph count three fewer triples because they merge `xsd:float`
literals with different lexical forms and the same value. The DBpedia manifest now names
all 38 inputs with their hashes, since `--data-path` names a file by its base name. The BI
driver failures come from a Sparkles budget refusal of one generated q4 instance, which
roadmap item 96 takes. No query regressed by 10% or more against the published figures
in interleaved runs of the published binary and this one.

**Left for Phase 1.**

BSBM Explore at 10M completed on 2026-10-19, and its figures and record are in
BENCHMARKS.md. Full-text queries at 1.05M were rerun one engine at a time on
2026-10-20 using the retained indexes, and their record includes the earlier
index-build measurements. WatDiv completed on 2026-10-20 with all 100 template
and engine results passing the answer checks. Its record includes the raw instance
timings and load measurements. In an earlier attempt, WatDiv's
last query was interrupted when QLever crashed, and its record included unfinished
hyperfine output as an extra query. The collector now excludes those temporary
files, and the shared timing helper prepares each engine separately so QLever's
cache operation cannot prevent a later engine's measurement. A server that dies
during timing records an engine failure without publishing its partial samples.
A broken preparation command against a responsive server still fails the harness.
DBpedia's warm phase failed after QLever timed out and restarted on another port,
because cache preparation still used its old endpoint. Preparation now resolves
the endpoint after the query probes and restarts, including for later throughput.
DBpedia also kept every answer-check server alive during warm measurements. It now
stops them, then warms, times and samples RSS for each engine alone, applying the
configured systemd memory limit without swap. CLIENT_CPU can pin its timed clients.
BSBM BI exhausted its eight-hour batch limit while Jena's driver continued after
repeated request timeouts. Each engine, mix and client count now has a configurable
1800 second wall budget, with bounded process-group cleanup and an explicit timeout
record without partial throughput. Successful runs retain their requested mix
counts. These repairs have regression coverage. WatDiv completed with the corrected
harness. The DBpedia 50M query rerun also completed on 2026-10-20, reusing the
2026-10-19 stores and load measurements. Its record contains all 155 warm cells,
155 cold cells and ten throughput cells. All timed requests succeeded. Jena and
Oxigraph disagree with the other three engines on two aggregate queries, and
Oxigraph’s separate answer check for `top-linked` exceeded its 300 second limit.
The timing limit was 600 seconds. These limitations are explicit in BENCHMARKS.md,
and the aggregate disagreements remain unresolved. The bounded BI rerun completed
on 2026-10-21 and its 55-cell record is published. Sparkles' generated driver
queries encounter HTTP 503 budget refusals, while QLever fails and the Jena and
Oxigraph drivers time out. Fluree's two completed driver cells have no successful
competitor for the result-count check and are not ranked. Fixed q4 and q5 have
unresolved answer disagreements, and QLever lacks complete fixed-instance answer
checks on q4 through q8. QLever is 12.6 times faster on the agreeing q2 instances
and 1.37 times on q3. These are observations of the 81478fbe binary, not a
comparison with the current head.
The runner leaves JAVA unset for Jena 6’s loader
so its pinned Java 21 is used, while BSBM keeps its separate Java 17 driver.

* The later batches of the standard refresh (A5). The settled-head refresh of
  2026-10-23 measured Sparkles at one head in every published suite. The
  regeneration of the BENCHMARKS.md tables from records without a numeric change (A3)
  remains open. `bench.sh` starts,
  checks and times one engine at a time in its default and `updates` modes since
  2026-10-18, as `suite_run` does. The published runs invoked `bench.sh` once per engine,
  so each engine ran alone there too. `bench-record.py` reads
  the results of `bench.sh` and of a small `bench-watdiv.sh` run, and both produce valid
  records. The runner also normalizes the full-text files into a common record. The
  DBpedia 50M record and figures are published, and `bench-summary.py` still reads raw
  files. Equals signs in sampled-input filenames were parsed as argument separators,
  collapsing 38 files into 28 manifest entries without hashes or byte sizes.
  The settled-head refresh fixed the input provenance and explained the two aggregate
  answer disagreements.
* A noise-floor control for each standard suite (§14) remains, and its commands are in
  BENCHMARKING.md. BSBM BI's driver cells wait for roadmap item 96.
* BSBM at 100M triples has not been tried, and the generator's heap defaults may need
  raising. SP²Bench at 100M triples will meet the 600 second timeout in its slower queries.
* Open question 1 is settled for LUBM and BSBM only in practice. The BSBM tools and the LUBM
  generator are fetched at run time, the SP²Bench release is BSD and also fetched, and only
  the LUBM queries, which come from a published paper, are committed.
* A CI smoke job in `ANSWERS_ONLY` mode (§14) is not wired in. BSBM would stay out of it
  because of its license.
* Phases 2 to 4 are untouched.

See [ROADMAP](../ROADMAP.md) item 1.


<a id="sp2bench-planner-follow-up-2026-10-21"></a>

### SP²Bench planner follow-up (2026-10-21)

Roadmap item 91 traced the `q8` and `q12b` losses to a selective author pattern
joined outside a UNION. Each branch planned its coauthor joins without that
restriction and generated unrelated walks before joining the author. On baseline
`a6e91187`, a fixture with 64 unrelated papers made the two queries produce 54,368
and 54,367 operator rows while returning two names and a true boolean.

The planner now distributes an eligible basic graph pattern into pure UNION
branches before choosing their join order. It builds the ordinary plan once and
reuses it whenever a bounded screen declines alternative planning. A borrowed shape
check and the existing cost and relation screen precede property catalogue and
variable-set allocation. Every anchor
variable must already occur in every branch. An ordinary branch must join scans
of the same unrestricted index relation with different variable sets, and the
ordinary estimated cost must exceed 32 cost units per branch. That work floor
uses the existing anchor row limit rather than host latency. Algebra and plan
inspection use iterative walks with explicit node limits. Hidden anchor columns,
cheap plans and branches without repeated unbound reads keep the ordinary path
before any alternative algebra is copied or planned.

For an admitted candidate, it plans the anchor to require an
estimate of at most 32 rows, limits it to eight triples and allows at most eight
branches. The extra anchor plan does no query execution. It also compares the complete
ordinary and distributed plan costs, choosing distribution only when its estimate
is lower. A small intersection that reads large inputs can therefore stay outside
the UNION. A branch may contain a
basic graph pattern and deterministic FILTER wrappers. A moved variable read by a filter must already be bound by that filter's
original basic graph pattern. This
preserves expression errors, BOUND and bag multiplicities. Property functions,
application callbacks, volatile expressions, EXISTS, OPTIONAL, SERVICE, LATERAL,
subqueries and assignments keep their original boundaries. Any compiled outer
filter retains the ordinary join. This preserves its evaluation count and placement
without assuming that extension aliases or dynamic calls are pure.

The same release queries over the checksum-pinned SP²Bench v1.01 generator's
50k fixture return the same 264 names and true boolean after the correction.
Their executed row counts fall from 875,171 to 6,439 for `q8` and from 861,737 to
4,856 for `q12b`. These local counts establish the removed work. They do not
replace the published Forge latency figures. The 10M performance acceptance and
the budget failures on the other item 91 queries remain open.

Regression tests cover irrelevant coauthor components, both join orientations,
duplicate hidden anchor bindings, repeated UNION branches, empty anchors and
filters whose variables would become newly bound. Explicit cursors check the
answers at batch sizes 1, 7 and 4,096 without eager materialization. Guard tests
keep effectful or scope-sensitive branches outside the transformation and bound
its expansion. A broad-anchor plan stays outside the UNION, as does a one-row anchor whose
large intersection would be repeated in every branch. Outer FILTER controls cover
native volatile functions, EXISTS, Jena UUID aliases, dynamic calls and a deterministic
expression in both join orientations. Test-only observations verify that cheap
shared-anchor self-joins and rejected high-read anchors do not enter eligibility
validation or alternative planning. Native timing diagnostics distinguish planning and total server time
from execution time, which excludes the optimizer's work.

### SP²Bench ASK candidate follow-up (2026-10-22)

The default-budget failure of `q12a` comes from an equality FILTER above a
Cartesian product. Eager ASK evaluates growing prefixes, but each prefix still
reserves its candidate pairs before applying that filter. The cursor can stop at
the first qualifying pair without reserving the whole candidate table.

Automatic execution now selects that existing ASK cursor for a bounded native
shape when the ordinary candidate estimate exceeds the query's row or memory
budget. The shape is a single variable equality over an independent product,
under ASK's limit and transparent projection. Both compared variables must be
certainly bound by their respective inputs. A bounded inspection admits only
plain scans, values, projections, sorts and joins over an immutable snapshot.
Extension calls, effects, other expressions and unsupported inputs keep the
ordinary path. Direct scans whose exact counts prove that the existing eager
prefix fits their budgets stay ordinary. Graph and repeated-variable discounts
cannot establish that bound.
An admitted product builds the smaller estimated input, as eager limited
execution does. The prepared plan is reused, and the boolean, timing,
cancellation and ownership behavior follows the explicit ASK cursor. Runtime
failures keep their partial execution plan and mark unfinished nodes incomplete,
including scans whose output accounting fails after input exhaustion.
Repeated HTTP ASK requests retain automatic admission even after their completed
body is remembered as quick. In-place scheduling does not establish that eager
candidate storage fits the next request's budget.

Regression cases preserve numeric, date and language value equality without
renaming variables. They distinguish a first qualifying solution from a false ASK
that genuinely consumes more candidate rows than its budget. Memory and produced
row limits remain enforced. Small ordinary ASK and SELECT policies are unchanged.
The historical Forge tables remain unchanged. Reference acceptance at 10M and the
remaining `q4`, `q5a` and `q6` failures are still open.


### SP²Bench string equality candidate follow-up (2026-10-22)

The `q5a` failure has the same equality-filtered Cartesian product as `q12a`,
but SELECT must retain every matching binding. A fixture using the original six
triple patterns produces a 6,144-row product, a 192-row matching bag and 32
DISTINCT answers. The ordinary product exceeds a 512-row limit before its filter
runs.

Eager execution can prune that product when the original intermediate row,
produced-row or memory budget cannot hold it. The filter must be one variable
equality over independent inputs, with both variables certainly bound. The inputs
must contain only scans, values, projections, variable sorts and inner joins.
Every compared runtime value must be a simple or `xsd:string` literal. A charged
lexical string index emits matching pairs in their original order and preserves
duplicates and term ids. The index, the matching pairs and the output are charged
against the memory budget before they are allocated, and every long loop checks
for cancellation. The original SPARQL equality filter still runs on the pruned
pairs, and a pruned subset never uses the unfiltered product's result-cache key.

Numeric promotion, language-tagged values, datatype errors, unbound variables and
mixed domains retain the ordinary kernel. No equality is replaced by RDF-term
unification, and input expressions, OPTIONAL, SERVICE and extension operators are
outside this admission. Products that fit their existing budgets stay ordinary.
Explicit streaming retains its existing operators. The fixture establishes
removed intermediate rows without a latency claim. The separate `q4` and `q6`
failures remain open.

The 10M acceptance ran on forge on 2026-10-23 with the original 10,000,091-triple
input and unchanged defaults. These were an 8 GiB query budget, a 200M-row limit, a
60 s deadline, automatic execution, the result cache off and spill off. The server
ran on one CPU with one Rayon thread. `q5a` returned 385,208 rows in 4.23 to 4.25 s
over three runs. Each answer matched an independent oracle, up to blank-node
relabeling. The pruned product emitted 1,137,394 rows, which equals the oracle's
count before DISTINCT, and query memory peaked at 166 MB. The previous build refused
the query because its 924,047,440,470-row product exceeded the row limit. The guards
`q8`, `q12b` and repeated automatic `q12a` gave the same answers and times on both
builds. These are diagnostic timings without the forge trim protocol. Item 1's
refresh of 2026-10-23 took the reference numbers with the trim protocol, and `q5a`
answered in a mean of 3.9 s over ten runs. The product itself runs on one thread,
and it takes about 3.4 s of the 3.8 s execution.

<a id="sp2bench-q4-and-q6-follow-up-2026-10-23"></a>

### SP²Bench `q4` and `q6` follow-up (2026-10-23)

The `q6` failure came from an OPTIONAL that shares no variable with the pattern
before it. Its only link is the condition `?author = ?author2 && ?yr2 < ?yr`, so the
generic left join formed the product of its sides before testing the condition. At
10M triples that product has 1,577,754,551,569 rows, and the row limit refused the
query in 0.3 s. The planner now builds a keyed left join when an OPTIONAL's sides
share no variable and its condition has a top-level conjunct `?a = ?b` with one
variable from each side. Equality between two different ids can hold only when
neither is an IRI or a blank node, so a left row whose value is one meets only the
right rows with the same id. A left row with another kind of value meets every right
row whose value is bound and is neither an IRI nor a blank node. An unbound value
meets no row, because `=` then raises an error and the conjunction cannot hold. The
whole condition is tested on these candidates 64K pairs at a time, so the answer and
its bag multiplicity are the product's. At 10M the candidate pairs number 7,439,035.
A cursor runs the same join natively. It indexes the right side's equality column by
id, keeps the right rows of other bound kinds in a list of their own, and tests the
condition on the rows that a left value reaches. The planner keeps the generic left
join when the query calls an application extension, because a registered function
could observe how many times the condition runs.

The `q4` failure has two parts. Its plan joins 88,192,293 pairs of articles of the
same journal before `FILTER(?name1 < ?name2)` and DISTINCT, and eager execution holds
that join at a peak of 5.69 GB. Item 1's reference run capped the server at 12 GiB,
which makes the query pool 5,344 MiB, so the pool refused the reservation with 503.
An automatic SELECT whose eager run exceeded its memory budget already ran again as a
cursor, but only when the query could spill. Item 96's automatic admission streams a plan
without spill when its eager output is expected to outgrow half of the memory the query
may use and the cursor's estimated state fits in that half. The planner estimates
26.7 million rows for the `q4` join, so admission keeps the query eager. The retry now
asks the same question as admission about the cursor, so one rule decides both paths.
An eager SELECT that fails its own budget or the shared pool runs again as a cursor
without spill when every operator streams natively and the cursor's estimated state
fits. The retry covers the plans whose estimates missed the eager failure, and it starts
no cursor that admission would have judged too large. The cursor holds 1.99 GB for
`q4`. A retried cursor that still outgrows the budget fails within it.

The other part is the answer's size. `q4` at 10M returns 41,073,618 rows, and their
TSV takes 1,955,839,207 bytes. That is larger than the default response budget of
1 GiB, so with the default settings the response stops at 1 GiB and the client sees an
incomplete body. No default budget can hold this answer, and `q4` keeps its error in
the benchmark table. With `--max-result-mb 4096` it answers within the other default
budgets. The access log recorded that truncated response as a complete answer, with the
outcome `ok` and all 41,073,618 rows. Item 99 fixed this on 2026-10-24. A streamed eager
body that reaches the budget sends what it had buffered, aborts the chunked transfer as
a cursor's body does, and is logged when it ends with the outcome `budget`, the bytes
sent and the rows written whole.

The comparison in `q4` was also slow. An eager filter decoded both name columns before
comparing them, and at one thread that took 2.0 s of the 2.4 s eager run at 1M. Two
stored simple literals now compare without decoding. The base vocabulary sorts keys
`"` lexical 0xFF, which places a string after the strings it is a proper prefix of, so
id order alone does not decide their order. Each string's floor, the first id whose key
starts with its lexical form, does. A smaller id is the smaller string unless it lies
at or above the larger string's floor. An eager filter computes the floor once per
distinct id in a cache of each worker, which holds at most 2^20 ids and is charged to
the query. A cursor batch compares the two keys directly and charges the keys it
reads, as its decoding does. Other kinds of values keep the generic comparison. X14's
item 1069 later replaced both with a charged floor cache that lasts the query and serves
eager tables and cursor batches alike.

The answers were checked against other engines and an independent oracle. At 10M the
`q6` answer has 906,313 rows and the same exact and value digests as Jena's answer in
item 1's reference run. At 1M Sparkles and Jena agree on `q6`, with 62,948 rows, and
Oxigraph timed out at 600 s. At 1M Sparkles and Oxigraph agree on `q4`, with 2,583,025
rows, and Jena timed out. A Python oracle that reads the N-Triples file and pairs the
names of each journal's authors gives the same 2,583,025 pairs as the eager and the
streaming answers. At 10M the sorted `q4` answers of the base build and of this build,
eager and streaming, are identical.

Regression tests cover the q6 fixture against an oracle, an OPTIONAL whose product
exceeds the row limit while its keyed pairs fit, and values that mix IRIs, blank
nodes, numbers equal by value with different ids, language strings, unknown datatypes
and unbound values, compared with the generic left join. A q4 fixture fails eagerly
within a 1 MiB budget and answers through the retried cursor without spill. String
order tests cover prefixes, empty strings and non-ASCII strings below and above the
4,096 rows where the eager kernel starts, with numbers, a language string and an IRI
among them.

An A/B on forge ran the 17 queries at 10M with SERVER_MEM_MAX=12G and the default
budgets, two interleaved rounds of 10 runs after 2 warm-ups for each build. The base was
1c4583e9. `q6` answered in a mean of 948 ms, and `q4` kept its error for the response
size. The other 15 queries stayed within 4% of the base, with `q5a` at 1.015, `q8` at
0.965, `q12a` at 1.001 and `q12b` at 0.975 times the base time. Single runs of `q4` on one
thread without the server cap and with `--max-result-mb 4096` measured the string
comparison. Eager execution fell from 46.3 s to 9.9 s, and a streamed response from
62.2 s to 30.4 s of wall time. These gains cost no memory. The eager `q4` peak
stays at 5.69 GB and the streamed one at 1.99 GB, and the keyed join holds its right
side's index of 24 bytes a row.

After the review fixes, three runs of `q6` in each execution mode on forge returned the
same sorted answer as before. Automatic and eager execution took 1.19 to 1.20 s of wall
time with a peak of 267 MB, and a streamed response took 1.25 s with a peak of 191 MB
through the cursor's keyed join.

Codex reviewed the work, and all five findings were confirmed and fixed. The keyed join
tested its condition on fewer pairs than the product, which an application function
could observe, so such queries keep the generic join. A cursor's string comparison did
not charge the keys it rebuilt, the keyed join did not charge its chunk of pairs, and
the eager floor cache could outgrow its charge. The keyed join first had no cursor
implementation, so strict streaming refused plans that it had run before.
A second review found that a finished cursor keyed join kept its equality index until
the cursor ended and that the index's list of other values grew without charging the
old buffer during a move. The index is now released with the join's other working sets,
and the list is counted, charged and allocated once. A third review asked for the
cancellation check that the list's fill pass had lost, and it was restored.
After the rebase onto item 96, a review of the shared rule found that the retry's test of
the cursor ran before every automatic eager run and planned each EXISTS pattern, which
slowed successful queries with many EXISTS filters. The test now runs only after an eager
memory failure, on a fresh plan that keeps the first run's deadline.

A forge A/B after the merge, over four interleaved rounds at 10M with a 16 GiB server cap
and `--max-result-mb 4096`, found that the fix for the first review's uncharged keys had
cost the cursor most of its comparison gain. Streamed `q4` took 53.8 s on the merged
build, 60.2 s on main before it and 25.7 s on the lane build before that fix, while eager
`q4` took 15.9 s, 35.9 s and 16.2 s. Each key of a cursor comparison had its own scratch
charge, and that charge took the query ledger about six times per comparison. The
comparison now reserves its keys within the cursor's decoding envelope, which covers a
key of the largest size seen so far on every worker, is charged once when it grows and
is released when the cursor ends. On atlas at 1M with four threads, an approximate
measurement on a shared host, streamed `q4` execution fell from about 2.7 s to 1.4 s,
eager execution stayed at about 0.4 s, and the answers stayed the same. A test counts the
ledger operations of 2,000 cursor comparisons against a filter that compares nothing.

### Remaining competitive benchmark losses

Roadmap item 307 follows the competitive query improvements and bounded durable-write
work. Its focused targets are bindings in every supported language, serial and
mixed-reader write performance, and DBpedia 50M `births-by-decade`. Remeasure each
with the resulting build before choosing further optimizations. Other published
losses remain documented and deferred. This work is separate from refreshing the
comparison records in item 1.

The first step rebuilds the loss inventory from the full benchmark tables as well as
[Known tradeoffs](../BENCHMARKS.md#known-tradeoffs). A case already brought
within the comparison's ten-percent tie band needs a matching measurement and an updated
record. Prioritize material persistent costs among the losses that remain, using both
the relative gap and its absolute cost. Roughly 10–25% gaps and 1–2 ms differences
remain low priority unless a simple fix benefits many cases. Keep accepted close cases
and deferred smaller losses visible with their measurements and reasons. An internal
A/B improvement alone does not establish that Sparkles leads the other engine.

| Work | Published evidence and coverage |
|---|---|
| Bindings in every supported language | Recheck every supported language API and binding, including the complete JVM, Python and Node comparisons, small queries, rdflib calls, adds, probes, exports and DELETE/INSERT WHERE. Item 33 coordinates changes and preserves transaction, term-conversion and iterator behavior. |
| Write performance | Recheck serial commits and the write rate under concurrent readers while preserving durable acknowledgements. Compare read rates and write latency tails alongside throughput, and keep the engines' synchronization policies explicit. |
| DBpedia `births-by-decade` | Recheck the 50M slice, where QLever leads by 4.9 times warm and 1.7 times cold. Guard the 1.24-billion-triple case and both cache states so that a smaller-scale win does not hide a full-scale regression. |
| Deferred comparisons | Retain BI q3, Explore q7 and q8, cold outlink queries, sparse and small cold reads, WatDiv L1-1 and changed-store `two-hop-count` in the inventory. Further engine work on these cases is deferred unless a simple broad fix emerges from the focused targets. |

The binding comparisons include Python's small VALUES query and rdflib's `contains`
and `Graph.value` calls. The JVM microbenchmarks include the fixed cost of entering the
native binding and constructing Jena results. A repair must preserve transaction,
term-conversion and iterator behavior rather than remove work that the public API needs.

Each comparison uses the same input digest, query, result format and qualified answers,
with matched compiler and cache settings where appropriate. Published numbers come from
quiet forge runs. Warm and cold cases remain distinct, and every cold comparison records
its eviction method. The write comparisons retain Sparkles' acknowledgement durability
and report a competitor's unsynchronized commits as a different policy. Keep this
profiling bounded and preserve synchronization when deciding whether the remaining
cost is worth further work.

The loss inventory also retains the documented memory and index-size differences under
item 40. Mapped file pages, reclaimable caches and private heap must be distinguished,
and text indexes must be compared with their predicate scope and features stated. These
are separate footprint tradeoffs. This follow-up does not silently reduce caches or
remove features to improve a ranking, and the standing priority remains speed unless a
memory cost is egregious.

Implement and review changes in independent groups, with correctness tests and broad
regression screens. Update README, BENCHMARKS and the corresponding spec outcomes only
when measurements support the new comparison. Record any accepted slowdown as roadmap
work and any measured rejected optimization in PERFORMANCE-EXPERIMENTS, retaining its
commit and revert. Completion requires current comparison records, treatment of the
material persistent gaps in the focused targets, and documented deferrals for accepted
close cases and the other published losses. The ten-percent tie band remains unchanged.
Improvement of the focused targets and their matching records completes this bounded
benchmarking work without requiring every comparison to lead.

### Keyed inner groups and short ASKs

BSBM BI `q2` links two disconnected groups with a FILTER equality. They now use a
keyed inner join instead of materializing their product. Candidate keys preserve value
equality for numeric and temporal datatypes, language tags and triple terms, and the
whole condition still tests each candidate. Eager LIMIT and ASK bound the larger input
in growing prefixes rather than evaluating both inputs completely.

Large native ASKs over these joins alternate input reads and stop at the first matching
pair. This retains prefixes of both inputs while both can produce rows, which can use
more memory than an ordinary hash join. When one input ends, the other input's old
history is discarded and only its active probe batch remains. Both index growth and
temporary buffers must fit the query budget before allocation. Automatic admission
keeps a cheap eager prefix only when exact scan counts prove that it fits, including
when named-graph statistics discount estimates.

A singleton triple pattern can supply a constant to other patterns and arithmetic
FILTER bounds in the same group. The planner reads at most two rows from a pattern
with one free variable and at most four estimated rows, and substitutes only a proved
single result. The output variable is reconstructed with its original RDF term.
Volatile filters, application callbacks and occurrences across algebra boundaries keep
the ordinary binding. This narrows BSBM Explore `q5` and SP²Bench `q12b` without changing
their answers. STRLEN comparisons with integer constants can test vocabulary keys
directly, preserving Unicode scalar counts, language strings and STR coercion.

Adversarial coverage exercises native ASK at batch sizes one, seven and 4096, empty and
disjoint inputs, late matches after EOF, graph-discounted estimates, value-equality
errors, unbound values, cancellation, deadlines and resource limits. Singleton tests
cover graph scope, duplicate solutions, RDF term identity, blank nodes, numeric bounds,
OPTIONAL, subqueries, paths, EXISTS and snapshots with a delta. The paired comparisons
are recorded below. Roadmap item 91 retains the remaining `q12b` cost.

### Matched query comparisons

The paired forge record for `2ec8a266` compares Jena and Oxigraph on the SP²Bench ASKs,
and QLever and Fluree on BSBM BI `q2` and Explore `q5`. Each engine ran alone, first
with five warm-ups and twenty timed requests, then in reverse engine order with ten
warm-ups and thirty requests. The input hashes and pinned engine binaries match the
published suites. The [record](../benchmarks/2026-10-25-competitive-query-pairs-forge.json)
keeps both passes and the answer fingerprints.

Sparkles answers `q12a` in a mean of 3.8 ms against Jena's 9.0 ms. Its pooled median
on BI `q2` is 20.54 ms against QLever's 162.30 ms, and on Explore `q5` it is 4.65 ms
against Fluree's 5.59 ms. The closest Explore `q5` instance is within 4% of Fluree.
A separate streamed data oracle derives the BI `q2` counts from feature-set
intersections and Product membership. All three ordered answers agree with it, and
their pooled fingerprint is the published Sparkles answer fingerprint.

The pure-demand comparison brings `q12b` inside the ten-percent tie band, at 4.0 ms
against Oxigraph's 3.7 ms. Its remaining 7.8% difference is accepted. Large `q4` answers
remain under roadmap item 91. Serial durable commit overhead remains under item 290.
The write work retains synchronization before acknowledgement.

### Limited pure UNION demand

Eager ASK execution compares work before the first UNION answer. An unfiltered scan
uses its requested prefix. VALUES, filters, sorts and probes keep their full estimates,
and joins include their eagerly built input. Nested UNIONs account for remaining
demand across their operands. A bounded whitelist of the whole ASK excludes
callbacks, expression calls, EXISTS, SERVICE and unknown operators. Only that admitted
consumer enables exact pure input demand on an unchanged snapshot without a finite
produced-row cap. The ordinary minimum request of 64 rows
could otherwise make a one-row cheap branch continue into an unnecessary wide operand.
SELECT and effectful consumers retain their order and demand policy. Explicit
streaming retains its execution and budget paths.
Reordering requires an unchanged snapshot without a total produced-row cap. Scan
rows use covering block upper bounds before graph filtering. Join outputs use the
product of their input bounds, UNION sums them, and pure unary operators preserve
them. Bounds must fit row and memory budgets. Index-probe joins retain their order
because available fanout metadata is an estimate. Full filtered work includes raw scan
work even when graph selectivity discounts the planner estimate. Pure demand
admission remains independent.

The asymmetric join regression keeps the wide scan skipped after a cheap branch
answers. An immediately answering scan reads only one row and skips a substantial
false operand whose 10,000 rows the full-result cost ranking had visited. A total-work-capped
filtered branch still refuses its physical 64-row input when the row budget is one.
The separately admitted uncapped pure path answers after one physical input row.
Further tests cover false and empty unions,
duplicate and unbound VALUES, graph scopes, constant bindings, cancellation, deadlines,
memory and produced-row budgets. A volatile callback branch keeps its original 64
calls. A nested pure UNION retains its effectful consumer's 127 correlated SERVICE
evaluations, and explicit streaming still visits the original first operand.
Competing-operand tests keep a 10,000-row eager VALUES table and a nested false arm
skipped when the first operand can already answer within a 64-row budget.
The capped VALUES cases also cover 65 and 100 rows and a total produced-row limit of
300. The physical-work controls run without row caps too, so a resource gate cannot
hide an incorrect first-answer or nested-demand estimate. A mixed default/named graph
case keeps its 24-row VALUES answer within a 40-row cap despite a discounted competing
scan estimate. A 400-row false filter behind 1,000 VALUES rows retains the original
order under a 3,420 produced-row cap and produces exactly 3,001 rows. Reordering had
added geometric scan retries and refused at 3,464 rows. A further test keeps a bounded
filtered answer ahead of two 32-row VALUES inputs with UNDEF keys. Their 1,024-row
compatible join exceeds its 1,000-row cap despite a 22.4-row planner estimate.

### Pure prefix propagation

The projection-only policy still expanded one requested answer into 64 input rows
through constant bindings, filters and index joins. A direct regression demonstrated
all three inputs reading 64 rows. The admitted pure eager consumer now passes its
actual demand through those operators and the limited side of ordinary joins. Full
VALUES and join build inputs retain their materialization rules. Insufficient prefixes
still grow by eight under the ordinary physical resource checks. Finite produced-row
caps and changed snapshots keep the original minimum prefixes, as do SELECT,
effectful consumers and explicit streaming. The regression requires native index-join
execution and one input row for each admitted case, with separate 64-row controls for
finite produced budgets and an unmerged snapshot. This demand policy does not need
to reorder index-probe branches or certify their estimated fanout.

A broader execution check found that a filtered join with its first match at row nine
rebuilt its thousand-row input three times under prefixes one, eight and sixty-four.
The ordinary prefix built it once. Retrying operators now keep the ordinary prefix
when their input would restart a full join build and conservative whole-consumer bounds
prove that widening fits the row and memory limits. Tight budgets retain exact demand even
when this can repeat build work, which remains under roadmap item 292. Projections and constant bindings
preserve exact demand so they do not drain additional UNION operands. The physical
regression checks the same answer and one build in both cases, with result caching off.
Nested-join and native probe controls keep exact demand when a bounded child would
expand beyond the consuming operator's row limit. Unknown probe bounds retain exact
demand.

Additional data-oracle controls vary vocabulary, sizes, uniform and skewed keys,
Unicode literals, duplicate solutions and updates while retaining old snapshots.
They compare eager execution and cursor batches with independently enumerated answers.
Pure UNION ASKs are checked against full SELECT answers for early, late and absent
matches in both operand orders. These controls establish broader semantic coverage,
without claiming that every workload becomes faster.

### Pure ASK comparison and small costs

The exact `b26ce6a9` build used the same compiler signatures and SP²Bench source digest
as the `4f2e1633` baseline. Four interleaved processes with 20 timed requests each gave
`q12b` a median ratio of 0.786. A native plan capture reduced produced rows from 18,022
to 528 while keeping the original index-probe branch order. The final document prefix
was 64 rows rather than 512 after the shorter retry ladder found an answer.

Two reversed engine orders, each with 15 warm-ups and 60 timed requests, put Sparkles
at 4.026 ± 0.139 ms and Oxigraph 0.5.11 at 3.735 ± 0.129 ms. Both returned the same
boolean answer on the same data. Oxigraph retains the lower mean, and the 7.8%
difference is accepted inside the ten-percent tie band. The
[comparison record](../benchmarks/2026-10-25-pure-ask-prefix-q12b-forge.json) keeps the
samples and source provenance. This closes the competitive `q12b` target without
requiring further tuning of its residual cost.

All 32 A/B answer checks matched, including true, false and empty ASK controls. An
additional false query distributes the common anchor into both branches so that the
native plan retains the admitted root UNION. Its median changed from 8.542 to 8.590 ms.
Its produced rows rose from 43,497 to 44,387 and its maximum reported run count from
four to ten. Finite produced-row caps therefore retain the original prefix policy.
The remaining A/B controls accepted median increases of 0.5–4.7%, including small
changes classified as variation. Roadmap item 292 retains these costs for low-priority
verification and a fix only when a material persistent cost or a simple broad benefit
justifies it.

The 30-query Namespace screen returned matching answers and no pooled slowdown. Its
tiny-query results varied substantially between server processes, so they do not
establish broad speedups. A pinned Intel guard covered the twelve short-query cases
with eight A/B/B/A rounds and 100 timed requests per query and process. All answers
matched. `count-all` rose from 3.777 to 4.045 microseconds, or 7.1%, and `values-star`
from 13.652 to 14.230 microseconds, or 4.2%. Other positive native changes were at most
1.6%. These small costs are accepted under item 292, with no query at least 10% slower.
The query subset is accepted without further tuning of the close `q12b` result.

### Secondary index probe spans

LUBM `q2` spent most of its execution checking students against every degree row of
their university, although both variables were already bound. A single two-column
index probe now verifies secondary ordering within each primary-key span and narrows
that span by the bound secondary value before checking combinations. It uses the
existing table, preserves duplicate multiplicity and input order, and keeps the full
compatibility scan for unbound or unordered secondary values.

The physical-work regression falls from 524,288 compatibility checks to 128. Actual
read tests compare generic and eager joins with native batches of one, seven and 4096
over duplicate bindings, graph scopes, merged defaults, updates and old snapshots.
Both narrowed and retained fallback cases keep row, produced-row, memory, cancellation
and deadline checks.

On the exact 24,312,703-triple closure, an A/B/B/A forge comparison reduced the `q2`
median by about 89%. Both engine orders beat pinned QLever. The combined sixty-request
means are 26.8 ms for Sparkles and 60.6 ms for QLever. All 56 answer checks across the
four full-suite processes match the published QLever fingerprints. The
[record](../benchmarks/2026-10-25-lubm-secondary-probes-forge.json) keeps those controls
and both peer orders.

No LUBM control or repeated Namespace flag reached the 10% regression threshold.
The accepted LUBM guard medians include increases of 4.0% on `q10` and 2.4% on `q13`.
A pinned Intel rerun of five synthetic flags kept client times flat while `path-plus`
server time rose from 8.00 to 8.51 microseconds. Roadmap item 291 tracks these small
costs, including possible code-placement effects. Durable single writes remain open.

### Short-query checks after keyed inner groups

The Namespace guard against `a5847311` used matching compiler signatures and returned
the same answers for every query. It passed the regression threshold while accepting
small increases for `class-predicates`, `exists-join` and `two-hop-count`. These effects
remain unconfirmed on Intel. Roadmap item 299 tracks matched Intel checks and a fix for
any confirmed cost. The screen does not establish current parity with other engines.

### Independent BSBM answer checks

The correctness audit added a source-data oracle for BI q6 and q7 and record version 3.
The recorder binds each verdict to the dataset digest, query digest and captured answer
fingerprints. It preserves different fingerprints for equivalent numeric scores and legal
LIMIT ties. BI q6 captures from all five engines pass the numeric bounds, and every
successful retained q7 capture is a legal tied selection. The retained Fluree q7 capture
has 80 pooled rows and replaces an unavailable 77-row fingerprint. Timing samples are
unchanged. New unresolved majority mismatches use `answer-disagreement`, while a failed
independent oracle uses `wrong-answer`. Readers retain support for versions 1 and 2 and
refuse unknown versions.

A separate direct check confirmed Sparkles' three fixed instances each of Explore q8,
q11 and q12 against the generated triples. BI q2 also passed a direct feature-intersection
oracle. BI q3 and q8 and the full DBpedia births-by-decade disagreement still lack direct
data-oracle checks. No minority engine's semantic error follows from a majority alone.

### Expression sort-key cost after the dependency refresh

The source comparison from `6d55f1e6` to `6724abe9` includes the dependency refresh,
parser and numeric repairs, rendering preferences and documentation changes. A
matched-build forge control at 1.05M triples runs eight A,B,B,A rounds with one query
thread, five warm-ups and 40 timed requests in each fresh process. The
`expr-order-key` execution median rises from 1.104797 to 1.120524 ms. The ratio is
1.014235, with a paired-round 95% interval of 1.011584 to 1.016480. Complete HTTP
wall time is unchanged within its interval. The standard TSV references agree, and
all 1,280 native answer checks agree within the native fingerprint format.

This consistent 15.73-microsecond cost is accepted while retaining the correctness
repairs. It is not classified as noise and does not isolate a dependency as the
cause. Item 748 tracks attribution and recovery. The
[manual record](../benchmarks/synthetic/runs/2026-11-05-dependency-refresh-expr-order-key/README.md)
preserves the inputs, build identities, raw samples, fingerprint limitations and
analysis. Later performance work requires its own acceptance evidence.

### Query costs after Individuals and metrics

The feature comparison from `d248f277d2219d171eb1904e76c88ba41b573e5b` to
`87a139e2c7591661b49c14f66d50accae105fc6c` covers Individuals paging, on-demand
ontology metrics and answer-checking repairs. Its standard query screen matched
all answers and passed the normal execution threshold. Smaller execution or
complete-request increases remain unconfirmed and are followed under item 750.
Passing the screen does not establish zero cost or a production regression.

The leads are `contains`, `count-all`, `distinct-join`, `employee-docs`,
`expr-agg-arg`, `expr-bind-group`, `expr-order-key`, `lang-filter`, `not-exists`,
`optional-chain`, `optional-count`, `order-by-full`, `predicate-subjects`,
`range-topk`, `regex-iri`, `star-lookup`, `subquery-agg`, `two-hop-count` and
`types-grouped`. Each remains in the follow-up even when only one timing measure
increased. Their screen magnitudes are not benchmark-host results.

Confirm this exact source pair on a quiet benchmark host with matching production
build settings and compilers, pinned interleaved runs on one and twelve query
threads, and complete answer checks that preserve ordering and LIMIT semantics.
Record server execution and complete HTTP wall time separately, including the
short queries and effects sensitive to code generation. Each lead needs its own
recorded disposition, including a cost not reproduced or judged to be noise, and
confirmed costs need attribution and recovery.

The screen pair uses GCC 16.2.0, Clang 21.1.8 and Rust 1.99.1. Keep its evidence
separate from comparisons built with GCC 15.3 and Clang 23. Items 696, 703, 747
and 748 retain their earlier source comparisons. Their overlapping query names
can guide attribution but do not establish the costs of this feature comparison.

### Small query costs in the integration screen

The matching-compiler Namespace comparison of `a5847311` and `4f2e1633` returned the
same answers for all 30 queries. Four A,B,B,A rounds at 100,000 generated people gave
server and client geometric means of 0.970 and 0.956 for the later build over the earlier
one. The first screen flagged `count-all`, `distinct-obj`, `employee-docs` and
`exists-join`. Eight rounds with 20 warm-ups and 100 timed requests per process cleared
them, with server ratios from 0.979 to 1.004 and client ratios from 0.991 to 1.003.
These timings do not establish significance or a cost on Intel.

The gate accepts the remaining small increases while the consolidated item 1754
ledger tracks confirmed Intel observations (absorbing earlier items 306 and 328).
This includes noise candidates and client-only variation. The ratios below use
the longer rerun for its four queries and the initial screen otherwise. Item 299
remains open in Wave G for its recorded comparison.

| Query | Server B/A | Client B/A |
|---|---:|---:|
| `class-predicate-list` | 1.003 | 0.942 |
| `class-predicates` | 1.027 | 0.995 |
| `contains` | 1.012 | 1.048 |
| `distinct-join` | 1.042 | 1.057 |
| `employee-docs` | 0.998 | 1.003 |
| `exists-join` | 1.004 | 0.993 |
| `expr-agg-arg` | 1.031 | 1.062 |
| `expr-bind-group` | 1.030 | 1.022 |
| `expr-order-key` | 1.007 | 0.975 |
| `regex-iri` | 1.013 | 0.981 |

The Intel check uses the same source revisions, compilers, data and query settings, with
both engines run alone on the host. It checks the small queries that Namespace cannot
resolve and profiles any repeated instruction or latency increase before choosing a fix.
No row is removed merely because its increase is below the push gate.


### Atlas query costs after reasoning integration

Item 328 tracks the comparison of `516bb774` with `3a3a37a1` on `atlas`. Both
release binaries came from `stanley` with the same compiler and runtime libraries.
All 30 queries returned matching answers on 100,000 generated people. No execution
median rose by 10%. The largest relative execution increase was 5.3% on `star-lookup`.

The table gives increases in microseconds between the two medians. A dash means
the later build was faster or tied in at least one of the four A, B, B, A rounds
or its median increase was at most 0.5 µs. Each process served 20 timed requests
per query after three warmups. HTTP time includes execution.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `class-predicates` | — | 44.00 |
| `exists-join` | 8.35 | — |
| `group-avg` | 24.70 | 43.50 |
| `lang-filter` | — | 1.50 |
| `optional-chain` | 91.73 | — |
| `optional-count` | 3.66 | — |
| `order-by-full` | 330.72 | 1003.00 |
| `star-join` | 23.66 | 22.50 |
| `star-lookup` | 3.38 | — |

The next Atlas comparison used `516bb774` and `29c996f0`. The later binary
was byte-identical to the one built from `3a3a37a1`. All 30 answers matched.
On the eight-round repeat with 40 requests per query, median execution time
for `values-star` rose from 17 to 19 µs, a 12.4% increase using unrounded
times. Median HTTP time was unchanged at 1.982 ms.

The following increases use the same rule as the first table. The eight-round
repeat replaces the first measurement for `values-star` only.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `employee-docs` | 1.95 | — |
| `exists-join` | 13.55 | — |
| `expr-bind-group` | — | 2.00 |
| `group-avg` | 18.26 | 27.50 |
| `lang-filter` | 11.29 | — |
| `optional-chain` | 82.59 | 165.50 |
| `order-by-full` | 440.85 | 1300.50 |
| `star-join` | 25.97 | 31.50 |
| `star-lookup` | 4.09 | — |
| `values-star` | 2.10 | — |

The index join now tracks total buffer capacity as each table grows. This
avoids rescanning the other tables and preserves the memory checks before
and after each allocation.

On Atlas, `3da88a0e` matched all 30 answers from `516bb774`.
The eight-round repeat measured an 11.0% execution increase on `path-plus`.
The table uses that repeat for `path-plus` and the four initial rounds for
the other queries. The same thresholds apply throughout.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `employee-docs` | 0.97 | — |
| `expr-bind-group` | 2.47 | — |
| `group-avg` | 19.31 | — |
| `knows-reach` | 72.92 | 126.50 |
| `optional-chain` | 57.50 | 334.00 |
| `order-by-full` | — | 1828.00 |
| `path-plus` | 1.05 | — |
| `regex-iri` | 18.07 | 26.00 |
| `star-join` | 27.25 | 41.00 |
| `star-lookup` | 5.68 | — |
| `values-star` | 1.81 | — |

The comparison of `516bb774` and `8e7ea9c5` on Atlas returned the same
answers on all 30 queries. No execution median rose by 10%. The following
increases met the same thresholds in the four initial rounds.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `employee-docs` | 1.122 | — |
| `optional-chain` | 53.01 | 148.5 |
| `optional-count` | 2.211 | — |
| `order-by-full` | — | 1511.5 |
| `star-join` | 28.646 | 68.5 |
| `star-lookup` | 1.68 | — |
| `subquery-agg` | 1.065 | — |
| `two-hop-count` | 5.909 | 16.5 |

Two further Atlas comparisons used the same `516bb774` baseline. All 30
answers matched in each comparison. At `89a4bfce`, no execution median rose
by 10%. These increases met the same thresholds across four rounds.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `lang-filter` | 42.941 | — |
| `optional-chain` | 60.268 | — |
| `predicate-subjects` | — | 64.500 |
| `range-topk` | — | 2.500 |
| `star-lookup` | 1.945 | — |
| `subquery-agg` | 1.705 | — |
| `values-star` | — | 2.000 |

At `fe929d19`, three queries crossed the execution threshold. The eight-round
repeat confirmed increases of 11.3% for `class-predicates`, 12.2% for
`count-all` and 12.3% for `distinct-obj`. The repeat replaces the first
measurement for these three queries. Each increase was less than 0.7 µs.

| Query | Execution increase in µs | HTTP increase in µs |
|---|---:|---:|
| `class-predicates` | 0.635 | — |
| `count-all` | 0.636 | — |
| `distinct-obj` | 0.547 | — |
| `employee-docs` | 1.384 | — |
| `expr-bind-group` | 1.922 | — |
| `group-avg` | 35.006 | 29.000 |
| `knows-reach` | — | 168.000 |
| `lang-filter` | 42.641 | — |
| `optional-chain` | 89.285 | — |
| `predicate-subjects` | 0.686 | — |
| `star-lookup` | 3.935 | — |
| `types-grouped` | 0.628 | — |
| `values-star` | 0.913 | — |

Item 328 also covers the Atlas verification of the batch containing the
reasoning format and declaration fixes against `516bb774`.

Before the next batch that changes query execution, repeat the comparison in
both orders on a quiet Intel host. Bisect persistent execution costs with the same data and query plans.
For increases confined to HTTP, measure response encoding and transfer separately.
Check each recovery against the original answers and rerun all 30 queries.

### BIND reuse across cursor batches

Automatic streaming of large groupings exposed a difference from eager expression reuse.
A computed BIND could evaluate the same stored temporal term again in every morsel,
although eager execution evaluated the expression once per distinct input. The cursor
now retains an optional map for pure expressions that read one variable. A bounded pilot
requires substantial observed repetition, or a repeated ID together with unchanged
snapshot predicate statistics indicating cross-batch reuse. It does not inspect query
names, function names or data identifiers. A bounded 64-node walk supplies only an
optional profitability hint. Estimates do not admit physical work or memory. Stored, delta, inline and query-local inputs use exact RDF term identity,
including lexical form and datatype. Cached errors remain unbound BIND results.

The map belongs to the query and its snapshot. It retains at most 65,536 entries and
charges about 6 MiB conservatively, beside the current batch. Dense inline integer
admission retains its smaller cap. Refused optional growth keeps a bounded partial map
and evaluates uncached keys normally. Identity copies, volatile expressions and
application callbacks retain their ordinary execution. Cancellation checks continue on
batches answered entirely from the map.

A physical control evaluates 32 stored date terms once across 12,288 input rows. An
independent calendar oracle covers leap days, negative years, year zero, invalid lexical
forms, timezones and the dateTime end-of-day boundary. Eager and native cursor answers
retain their values and RDF datatypes with caching enabled and disabled. Other controls
cover distinct lexical forms, local and unbound values, changed stores and retained
snapshots, optional memory refusal, finite physical work and cancellation.


The shared purity check also excludes ARQ's UUID aliases and dynamic function calls.
A dynamic target may invoke a volatile function even when its visible arguments repeat.
These calls and effectful extension functions retain per-row evaluation in eager and
cursor execution. A regression checks 5,000 distinct UUID outputs for direct aliases
and both dynamic call forms, with expression reuse enabled and disabled. Ordinary pure
extension functions remain eligible for reuse.


The first generic admission policy accepted any repeated pilot key. A matched forge
pilot found that one duplicate among 65,536 cheap inputs slowed strings from 40.60 to
47.26 ms and IRIs from 46.68 to 52.76 ms. The entirely distinct string control stayed
at 40.47 and 40.55 ms. The corrected policy requires at least one quarter repeated
pilot rows, or one observed repeat and a snapshot predicate-domain bound no larger
than four fifths of the estimated input. Changed snapshots decline the metadata hint.
Near-unique physical controls, bounded traversal and retained-snapshot controls cover
this correction. The rejected admission policy is recorded in PERFORMANCE-EXPERIMENTS.


The corrected source was measured against the matched pre-BIND source in a quiet forge
A/B/B/A pilot with three warmups and ten complete HTTP JSON requests per process.
The near-unique string control took 40.71 and 40.38 ms, and the IRI control took 46.88
and 45.99 ms. Low-repeat strings at 262,144 rows took 165.00 and 164.72 ms. A quarter
repeated input reduced strings from 40.70 to 39.01 ms and IRIs from 44.72 to 40.95 ms.
All answers and checksums agreed. These are internal source comparisons rather than
replacement cross-engine table cells.

The full-data births guard fell from 1,210.60 to 164.73 ms and retained all 171 groups.
The 50M slice stayed at 50.48 and 50.26 ms with all 80 groups. The corrected optional
admission forgoes the earlier 36.75 ms slice result because the pilot is sparse and the
global domain bound does not establish the required profit estimate. An independent
streamed RDF/calendar oracle verifies every slice group and count. The full guard checks
unchanged answers against the retained runtime and does not independently classify the
historical minority answer. Item 293 records conservative admission and later-skew costs.


The complete corrected-source matrix covers 63 combinations of term kind, scale and
reuse distribution, with matching generated checksums and exact build-pair answers.
The two all-thread flags are retained in the assessment record. Eight-process pinned
reruns with one Rayon thread clear their ten-percent flags. The small eager/date control
retains about four percent or 0.11 ms of cost in the longer pinned run, tracked under293.
Cold full-scale and Auto, Streaming and Eager answer checks pass. The paired50M QLever
run retains the slice loss rather than declaring it closed. Exact COUNT literal datatypes
differ between Sparkles' xsd:integer and QLever's xsd:int, while numeric values agree.

The bounded write assessment finds no justified production write optimization. Sixteen
processes retain durable acknowledgements, pass80000 churn state checks and offline
checks, and expose the different completed reader work in mixed throughput comparisons.
Direct synchronization and small absolute serial differences support deferring further
work under290. No change to durability or crash-recovery behavior is inferred.

#### Observed admission across batches

Item 293 replaced the one-shot pilot with admission that keeps observing after the first
batch. A first batch that declines seeds a sketch of one input key in sixteen, chosen by
a hash of the id, and later batches feed it until it holds 4,096 keys. A window of 256
sampled rows admits the map at one repeat in eight. The exact distinct count of the
expression cache's own pass over a batch admits it too, because eight hot keys can all
fall outside the sample. An admitted map evaluates its misses once per distinct key as
one column, and a missed key holds a pending entry until then, so its other rows in the
batch cost one lookup. The map is judged once it has seen 65,536 rows or filled, and it
is released when it answers fewer than one row in sixteen. The sketch charges 32 bytes
a key, 128 KiB when full, and the map 96 bytes an entry, about 6 MiB when full. Each
charge also holds a fixed 512 bytes and grows in steps of a sixty-fourth of the query's
memory limit, so it can exceed its entries by up to one step. A batch the map answers
charges 68 bytes a row while it runs, which covers its vectors and the hash table of its
pending entries. On more than one worker, the cost guard and the shared split
controller of the [X14 Outcome](X14-unified-executor/SPEC.md#cursor-bind-reuse-admission-item-293)
also decide admission and parallel evaluation.

The matrix behind the policy ran on `atlas` with synthetic inputs of dates, integers,
strings, IRIs and SHA1 keys of 2,048 to 262,144 rows. Its reuse shapes are unique keys,
one early duplicate, low and moderate repetition, strides of 8 and 16, uniform draws from a
domain of 60% of the rows, about half of them distinct, repetition that starts after one period of 65,536 keys, and hot keys late in the
input. Every comparison ran A,B,B,A rounds in one binary through its experiment
switches, with one server core and one Rayon thread unless noted, and every answer
agreed. Against the one-shot pilot, a period of 65,536 keys repeated over 262,144 rows
took 0.33 to 0.46 of the time and moderate repetition 0.82 to 0.91. Inputs whose map
never pays pay for the sketch, 0.3% to 0.9% on unique keys and 1% to 2% when the
repetition starts after 65,536 rows. Admission at one in eight against one in four took
inputs with a stride of 8 to 0.926 to 0.986 and joins with random repeats to 0.922 and
0.946, and moved no other input by more than 0.6%. The snapshot hint stays, since random
repeats became up to 1.21 times slower without it. The rejected thresholds and the
rejected skip of the per-batch pass are recorded in PERFORMANCE-EXPERIMENTS.

All server threads on a mask that includes the efficiency cores of `atlas` made STR of
IRIs about 3.5 times slower than one pinned core in both arms, 174 ms against 49 ms for
65,536 unique IRIs, and the same mask on the performance cores alone or with one Rayon
thread does not. Item 1082 follows that cost, which comes from parallel evaluation of
the expression rather than from reuse.

### Decimal arithmetic and inline date components

Item 432 profiled `births-by-decade` on the 50M slice with `perf` on atlas. About 47 of
its 50 ms went to the BIND of `FLOOR(YEAR(?d) / 10) * 10` over 40,790 joined rows,
about 1.1 µs per row, while the scans and the merge join took about 3 ms. Reusing the
expression per distinct input could not remove much of this, because 27,436 of the
40,790 dates are distinct. Grouping by distinct dates before evaluating the key, the
candidate named before profiling, would have saved at most a third of the evaluations,
so it was not built.

Most of the cost per row was decimal arithmetic. The `checked_div` and `checked_mul`
of oxsdatatypes count the trailing zeros of each operand with one 128-bit division per
digit, about twenty for an integer operand. Every decimal result was also written as
text and parsed back to find its inline id, and every inline date was written as text
and parsed again before YEAR read it.

A product of a decimal and a nonzero integer, and a quotient of two integers, now take
one 128-bit operation. Both return the oxsdatatypes result, including its overflow
errors, and a differential test compares them over 200,000 random operand sets. A zero
factor and other quotients keep the general path, because oxsdatatypes fails on some of
them where an exact result exists. Decimal values pack into their inline ids without
text, and YEAR, MONTH, DAY, HOURS and MINUTES read the fields of an inline date or
dateTime. A test checks these functions against the parsed literal for 810 dates and
dateTimes, and another groups decades over dates with timezones, negative years, a
normalized midnight, non-inline years and inputs whose YEAR is an error.

Paired measurements on atlas ran main `4196fb84`, the change `249f5f35` and QLever
0.5.48 alone over the same 50M slice indexes, with the complete-HTTP JSON timer of the
cursor assessment and result caches off. Four rounds gave each engine 80 warm requests
and 12 cold restarts after file-cache eviction. Warm medians were 48.9 ms for main,
4.7 ms for the change and 15.0 ms for QLever. Cold medians were 64.5, 29.8 and
33.6 ms. All three returned the same 80 groups and counts. On forge, the full
1.24-billion-triple store took 161.7 ms warm and 229.0 ms cold with main, against
58.9 and 109.5 ms with the change, over 20 warm requests and four cold restarts each,
and kept all 171 groups. The change shortens the work of each row and adds no state,
so inputs with many distinct dates pay no new cost and query memory is unchanged.

A Namespace screen of the same two binaries over the 30 synthetic queries at 1.05M
triples returned matching answers, with geometric means of 0.993 for server time and
1.000 for client time. `expr-bind-group` took 15% less server time. Its first pass
flagged `count-all`, `distinct-obj`, `predicate-subjects`, `values-star` and `minus`,
all under 0.3 ms with spreads between server processes of 44% to 220%. Eight rounds
of 100 requests brought every one of them within 6.5% of the base in server time and
within 2.8% in client time. Item 328 keeps the quiet Intel checks of these small
queries. The same-host QLever run is internal evidence. The paired forge comparison under
[births-by-decade after decimal arithmetic on forge](#births-by-decade-after-decimal-arithmetic-on-forge)
changes the published ranking and the loss list.

### `births-by-decade` after decimal arithmetic on forge

Item 432 paired `1acdc38a` with QLever 0.5.48 on forge over freshly loaded stores of the 50M
slice, with both host locks held and each engine alone. The complete-HTTP timer of the
cursor assessment ran 20 rounds, each with three cold restarts after file-cache eviction and
one warm process of 20 timed requests per engine. Sparkles took 3.9 ms warm and 27.5 ms cold
against 17.2 and 29.3 ms for QLever, where the same contract gave 50.2 and 68.1 ms before the
change. Warm, Sparkles is 4.5 times faster. Cold, it leads by 6%, inside the ten-percent tie
band. The hyperfine and curl timer of the comparative tables gives 7.1 and 37.8 ms against
13.5 and 43.8 ms, with five passes of ten warm requests and five cold restarts. Both
engines return the same 80 groups and one value fingerprint in every request.

The DBpedia tables and the loss list now show Sparkles ahead of QLever on this query. The
`births-by-decade` row of the 50M tables mixes this run for Sparkles and QLever with the
earlier run for the other three engines, and its footnote says so. The 1.24-billion-triple
guards stay internal A/B comparisons.

The run also shows that a Sparkles server process sometimes runs this query three to four
times slower for its whole life. One of 20 timer rounds took 15.4 ms for the process and one
of five hyperfine passes about 24 ms per request, against the usual 3 to 5 ms and 6 to
7 ms. The medians include these processes. A follow-up item records the investigation, since
the cause could be thread placement on the hybrid cores of the host, the frequency
governor or the parallel evaluation of the BIND. The
[run record](../benchmarks/dbpedia/runs/2026-10-31-births-by-decade-forge/README.md)
keeps both timers' samples and the failed attempts that preceded the run.

### Preparation-batch short-query control

An initial optional-count client-wall flag did not recur with a larger interleaved
Namespace sample or a pinned Intel control using the same binaries and matching
answers. The preparation changes retain their functionality without a query-specific
optimization. Item 328 remains the broader follow-up for short-query calibration and
any reproducible costs; this check does not establish a cross-engine performance claim.


### Query cost leads after Horn classification and kept frames

The matched-compiler Namespace comparison of
`7070fa7c1d01cf19d08895ce591dbffd2c6e7d34` with
`aaa6f015d813816e1572a1fd2d021caae570b0cf` returned identical sorted TSV answers
for all 30 queries at 100,000 generated people. No median server-execution or
client-wall ratio reached 1.10. The
[qualified report and immutable run record](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#horn-classification-and-kept-frame-screen-leads)
retain the exact binaries, compiler identities, four A,B,B,A rounds and samples.

Eight queries have a higher median in at least one measure, led by
`class-predicate-list` and `class-predicates` in server execution and including
`count-all`, `distinct-obj`, `employee-docs`, `lang-filter`, `minus` and
`optional-count`. The geometric mean and configured push threshold do not remove
those observations. Their Namespace process spreads do not establish a cost on
Intel, a regression or a mechanism. Item 752 preserves every lead even when it
is small, client-only or consistent with noise. These are separate from item
736's cold OWL mapping, item 749's Individuals scans and the older comparisons
of item 328.

Item 752 compares the exact accepted integration with `7070fa7c` after the push
on quiet pinned forge, preserving both timing measures, all queries under
0.3 ms and every additional positive median accepted from that build's own
screen. The same-host interleaved comparison retains matching compilers,
source and binary identities, data, complete answer checks and host conditions.
It uses the full 30-query set as controls and does not compare latency across
hosts. Repeated costs are profiled and bisected across the integration before
attributing them to execution bookkeeping, serialization, client variation or
code placement. A lead cleared by that comparison keeps its qualification, and
any confirmed accepted cost retains a named repair or further measurement.

### Short queries after evidence integration

The matched `5a7e4238` to `adc2dcbe` integration screen initially flagged `minus`,
`star-lookup` and `values-star` on Namespace. A longer rerun brought every change below
10%, and a quiet pinned Intel control measured −0.7%, −0.3% and +2.8% in server
execution. Client time stayed within 0.8%. All answers agree, with matching compilers
and exact retained binary hashes. The [qualified result and immutable samples](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#short-query-integration-control)
keep these internal comparisons separate from cross-engine tables.

Item 328 retains the accepted `values-star` drift of about 0.4 microseconds. Recheck
it when the short-query execution path next changes, distinguishing instruction cost
from code placement. A material persistent cost or a simple broad improvement should
drive further optimization.

### `values-star` after the startup and credential changes

A Namespace screen of the batch with bind-before-open startup and credential expiry
measured `values-star` about 16% slower in server time. Item 440 ran a pinned
interleaved check on forge of the parent `34b69139` against the flagged batch
`65e369db` and against `1acdc38a`, with 24 rounds and 200 requests per query and server
process. The flagged batch took 4.1% less server time than the parent, and `1acdc38a`
took 1.9% more, about 0.3 microseconds. The spread between server processes of one build
is larger than either change. Five of the six control queries move by at most 5.5% in
both directions, and `star-join` is about 8% faster in both builds. The flagged batch is not slower on forge, so no per-request lookup change
was needed. Item 328 keeps the small accepted drift of this query. The
[qualified result and immutable samples](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#short-query-check-of-the-startup-and-credential-changes)
keep the comparison separate from cross-engine tables.

### Standard capability integration screen

The `c0b2f7fb` to `a71fd2ab` comparison includes the standard local embedding, OCR and
encrypted backup capabilities, macOS key handling and the history-gap correction.
Matching compiler records and retained binary hashes identify both builds. The
Namespace comparison used 1.05M triples and returned matching answers across all 30
synthetic queries. Local model and OCR execution were unconfigured.

An eight-round rerun with 100 timed requests per query and server process brought
the initial `path-plus`,
`predicate-subjects` and `subquery-agg` flags below the 10% integration gate. It also
rechecked `optional-count` and `order-by-full`. Large timing spreads prevent a precise
cost claim from these Namespace results. Item 328 retains matched quiet Intel checks
of these queries, including the small accepted `order-by-full` increase. Further
optimization remains reserved for a material persistent cost or a simple broad fix.

### Wave A query losses

A forge recheck paired Sparkles `d65eaf40` with QLever 0.5.48 on SP²Bench `q11` at
10M, after item 431 stopped ranking every `rdfs:seeAlso` value. Over 60 pooled requests
in two passes with alternating engine order, Sparkles took 3.46 ms against QLever's
43.56 ms, and both returned the same ten rows. The SP²Bench table and the loss list use
the [run record](../benchmarks/sp2bench/runs/2026-10-31-q11-recheck-forge/README.md).

BSBM Explore `q7` and `q8` read an OPTIONAL review or offer pattern whole and joined it
with a handful of left rows. The probed OPTIONAL reads such a pattern only for the
left side's distinct keys through the index join's reader, when its cost model says
probing is cheaper. BI `q3` filters the 917,917 review dates twice, through
comparisons with `xsd:date` constants, and orders by a ratio that its SELECT expression
already computes. Comparisons decided on ids classify inline dates, dateTimes and numbers by
their ids and evaluate only the values near a constant, in the vocabulary or computed.
ORDER BY keys equal to a BIND or SELECT expression order by its variable. Each of the
three is an optimization flag, and the
[optimization guide](../internals/OPTIMIZATIONS.md) describes it.

The [forge run](../benchmarks/bsbm/runs/2026-10-31-wave-a-forge/README.md) paired
`47bec6f2` with Oxigraph and QLever in two passes with alternating engine order. Pooled
over three instances, `q7` takes 3.78 and 3.83 ms against Oxigraph's 4.09 and 4.03 ms,
and `q8` takes 3.75 and 3.63 ms against 3.96 and 3.93 ms. Sparkles `d65eaf40` took 5.21
and 5.79 ms. BI `q3` takes 31.49 and 33.03 ms against QLever's 28.95 and 29.46 ms,
where `d65eaf40` took 41.40 ms. Every instance returns the same answers from both
engines. The Explore rows leave the loss list, and the BI `q3` row now gives QLever
1.09 and 1.12 times.

The same run timed every BI template with twelve and twenty query threads, without
pinning the server to particular CPUs. Twelve is the number of logical CPUs of the
performance cores. Twelve threads make `q3` take 22.65 ms instead of 34.37 ms and `q5`
23.17 ms instead of 30.68 ms, but make `q8` 12% slower. On atlas, a host with the same
processor, the slower side of the `q3` hash join changes between server processes.
Work that lands on an efficiency core would explain both observations, but the run did
not control placement. Item 449 records the thread-count effect as a possible cause of
its slow server processes. The default pool keeps one thread per logical CPU.

The Namespace screen of the first version flagged `optional-chain` at +10.6%, which
sorted the left side's keys before the probe's cost check. It also flagged
`subquery-agg` at +25.6%, where a numeric comparison first searched the id ranges of
all 34 inline integer and decimal segments, about 3,800 decoded comparisons, for a
table of 2,000 groups. The probe now checks its cost from the left side's row count or
runs, and the comparison searches a segment only when one of its ids occurs. A pinned
interleaved forge comparison of `d65eaf40` and `47bec6f2`, with eight rounds and one
query thread, then measured `optional-chain` at +1.0%, `subquery-agg` at −7.0% and
`two-hop-count`, which Namespace flagged at +8.2%, at +0.2% in server time.
`optional-count` measured +4.9% in every round, from scanning the left side's keys
twice before an OPTIONAL probe that did not pay. Those scans now stop at the most keys
for which probing pays, and only an accepted probe checks for unbound keys. The same
comparison with that change measured `optional-count` at +1.9%, about 10 µs, and
`subquery-agg` at −7.9%, and every other query within 2.2%. A follow-up item records
the remaining `optional-count` cost.

### Query threads on hybrid cores

Item 449 measured on forge, an Intel Core i5-13500 whose logical CPUs 0 to 11 are six
performance cores with two threads each and whose CPUs 12 to 19 are eight efficiency
cores. The governor was `powersave` with the `balance_performance` energy preference on
both kinds of core. A harness started one server process per configuration and round, in
rotated order, over the BSBM 10M store and the DBpedia 50M slice. It set the process's
CPU affinity and `RAYON_NUM_THREADS`, and could pin every thread but the query pool's
after startup. It timed three untimed and fifteen timed requests of every BI instance and
of `births-by-decade`, read the server's own time from the access log, and attributed the
CPU time of every thread to its kind and to the kind of core it last ran on. Sparkles
`4bd70845` was the base. The
[run record](../benchmarks/bsbm/runs/2026-11-02-hybrid-placement-forge/README.md) keeps
the harness, every record and the summaries.

The efficiency-core hypothesis holds for BI `q3` and not for `births-by-decade`. With the
default twenty query threads, the third `q3` instance took a median of 39.2 to 41.9 ms
across three runs, and 23.8 to 24.1 ms with twelve or sixteen threads. The request thread,
a runtime worker that drives the sequential parts of the plan, spent 29.5 to 41.8 ms of
CPU per request with twenty threads and 20.7 to 26.6 ms with fewer in all but one process.
With a query thread on every logical CPU, the request thread often found only an
efficiency core free when the pool's work ended, and stayed there. A process confined to
the performance cores took 28.9 ms and one confined to seven efficiency cores 32.3 ms.

`births-by-decade` took about 15 ms for a whole process even when the process ran on six
performance cores alone, in one of four processes there against three of four with the
default. The slow processes answered it as an automatic cursor. Automatic admission
streams its grouping of an estimated 28,565 rows, and the cursor evaluated the BIND of
`FLOOR(YEAR(?d)/10)*10` on the request thread, because a batch of 4,096 rows is below the
row count from which eager execution maps expressions in parallel. The cursor took 8.6 to
13.6 ms and the eager plan 2.1 to 2.3 ms. The server's history of quick texts made the
next run of a quick text eager and the next run of a slow one automatic, so a process kept
whichever mode its first runs left it in.

Three changes follow. A cursor batch maps its first 256 rows on the request thread and
times them, and maps the rest over the query pool in pieces of 256 when they would take
more than 0.2 ms, with the pieces charged to the query's memory budget. A text whose
automatic cursor answers whole in 10 to 50 ms has its next run tried eagerly, once, on the
blocking pool. One request claims the trial, and the trial and a run as the cursor after a
memory failure share one deadline and one set of cumulative budgets. The history keeps
each text's fastest eager and fastest cursor run and runs the text in the faster mode, so
that one slow run does not hold it in the slower one. On Linux, when the process may run
on cores of both kinds, the runtime's threads run on the performance cores and the query
pool leaves one logical CPU free for every four efficiency cores, 18 threads on forge.
`serve --request-cpus all` keeps the earlier placement. The server finds the two kinds
in `/sys/devices/cpu_core/cpus` and `/sys/devices/cpu_atom/cpus`, which Linux provides
for Intel hybrid processors. Without those lists, on macOS and on processors with one
kind of core nothing changes.

Pinning the request threads with twenty query threads took `q3` to 23.3 ms against
18.5 ms with sixteen, and sixteen threads without pinning made `q6` and `q1` slower.
[PERFORMANCE-EXPERIMENTS.md](../PERFORMANCE-EXPERIMENTS.md#server-and-request-handling)
records both. Over four rounds each, sixteen and eighteen threads with pinning summed to
1,262.5 and 1,241.3 ms over the medians of all 25 requests, against 1,320.3 ms for the
default, and a later comparison of the two gave 1,272.8 and 1,273.0 ms. Eighteen threads
took `births-by-decade` in 3.71 ms against 4.14 ms with the client on a performance core,
so the default leaves two CPUs free.

The final measurements of `bf2b473c` held both forge locks. In four rounds of the harness
the server's own median over every timed request fell from 30.19 to 18.44 ms for `q3`,
from 15.53 to 12.59 ms for `q6` and from 5.06 to 3.76 ms for `births-by-decade`, and no
template became slower by more than 0.3 ms. The third `q3` instance took 23.1 to 24.1 ms
in each final process and 32.7 to 47.6 ms in each base process. With `--request-cpus all`
the final build took 26.60 ms for `q3`, so placement causes that gain. Over twelve
processes of `births-by-decade` alone the base had two at about 15.4 ms and the final
build none, with every process between 2.94 and 4.14 ms. As an explicit cursor the query
took 3.2 to 3.3 ms against 8.6 to 13.1 ms for the base.

The complete-HTTP timer of the [births-by-decade
run](../benchmarks/dbpedia/runs/2026-10-31-births-by-decade-forge/README.md), over twelve
rounds with the client on CPU 11, gave warm medians of 4.73 ms for the base, 4.77 ms for
the final build and 16.78 ms for QLever, and means of 6.88, 4.57 and 16.14 ms. Three base
processes had warm medians from 13.2 to 14.7 ms and no final process did. All three
engines returned the same 80 groups. In BSBM BI passes with the published contract, `q3`
went from 31.46 ms against QLever's 29.18 ms with the base to 25.41 and 24.25 ms against
27.62 and 27.49 ms with the final build, and Sparkles led QLever on every BI template in
both final passes. The [run
record](../benchmarks/bsbm/runs/2026-11-02-hybrid-placement-forge/README.md#final-measurements)
gives every table.

The default pool on a hybrid processor is smaller, so a query whose time is all parallel
work has two of twenty threads fewer on forge. No measured query became slower for that
reason. The eager trial runs one eager query for each text whose cursor is slow, under the
request's own budgets. BI `q1`, `q2` and `q5` instances take one of two times in each
server process under every configuration measured, such as 11 to 13 ms or 16 to 17 ms for
a `q2` instance, so their pooled medians move between comparisons. Item 575 looks
for the cause. The history's fastest runs do not age, so a text whose costs change after
writes keeps its earlier mode until the history forgets it, which item 577 covers.
Item 576 measures other hybrid processors and macOS.

A text that runs quickly in both modes settled on the faster of its first two runs. The
first run of a text is an automatic cursor and the second is eager, and each meets its
mode's code and data for the first time. On atlas, a warm cursor answered the synthetic
`expr-bind-group` in 0.41 ms of execution and a warm eager run in 0.65 ms, but with the
correlation-aware estimates of item 454 the first cursor run took about 0.2 ms longer, a
median of 1.19 ms of server time, and lost to the first eager run in most fresh servers.
Those servers answered the query eagerly for their whole life, and the Namespace screen of
that batch read it at 1.465 of main. The history now counts the runs of each mode, up to
two. When both modes' fastest runs are quick and the run just recorded is quick, the next
run goes to the slower mode while it has run only once, and the earlier rules decide
after that. A text therefore runs at most twice in its slower mode, and a slow run, an
eager failure, an ASK and the eager trial keep their earlier rules. Every fresh server of
the fix answered `expr-bind-group` as a cursor from its fifth request on, while 29 of 32
servers of a build of main answered it eagerly in one A/B on atlas. The fix ran it at
0.620 of main on atlas and 0.852 on Namespace, with the 30 queries of the screen at a
geometric mean of 0.956. The
[synthetic results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#execution-mode-of-quick-texts-in-fresh-servers)
give the measurements. Item 708 looks for the cold cost of the first query after 454.

### Request placement under concurrent load

Item 583 measured the placement of item 449 under the mixed load of `scripts/bench.sh` on
atlas, an Intel Core i5-13500 like forge. Sixteen `star-join` readers ran through `oha`
and one writer committed new literals for 30 s on a fresh copy of the 1.05M store, with
Sparkles alone on the host. With every request thread on the performance cores, Sparkles
`b62d3722` answered a median of 2,005 reads and 241 writes a second over three rounds,
against 2,354 and 360 with `--request-cpus all`, and forge's published run before item
449 had 2,491 reads and 374 writes a second. A harness that read every server thread's
`/proc/<pid>/task/*/schedstat` and the busy time of each CPU over the window found the
cause. With the placement of item 449, the twelve logical CPUs of the performance cores
were 95% busy and the eight efficiency cores 33%, and the request threads waited a
median of 131 s in the run queues over the 30 s. With `--request-cpus all` the two kinds
were 79% and 92% busy, and the request threads waited 30 s. A query pool of 20 threads
with the placement and one of 18 without it changed neither rate, so the pool's size
does not cause the loss. Running each update's work on every CPU while the reads stayed
on the performance cores raised writes to 309.0 a second and left reads at 1,995, as
[PERFORMANCE-EXPERIMENTS.md](../PERFORMANCE-EXPERIMENTS.md#server-and-request-handling)
records.

Fewer clients favour the performance cores. With two readers and the writer, the
placement of item 449 answered 527.5 reads a second against 404.9 with
`--request-cpus all`, and with four readers 1,024.7 against 964.0. With eight readers it
answered 1,603.8 against 1,652.4. The write rates at two to eight readers take one of two
values in each run under either placement, so three runs do not rank them. So request
work now runs on the performance cores only while at most one request per physical
performance core is in flight, six on atlas and forge, and on every CPU when more are.
The count includes the request itself and every request whose response is still being
sent. A thread places itself when it starts a request's work, on the receiving thread,
on the blocking pool or in a streaming producer, and calls `sched_setaffinity` only when
its placement differs from the one the load asks for, so a steady load makes no system
calls. A new thread inherits the CPUs of the thread that creates it, so the runtime's
workers and blocking threads move to every CPU when they start. The engine's block
decoders, change log writer and vocabulary sync worker start with the first request that
needs them, which on a fresh server runs alone on the performance cores, and an earlier
build of this change left them there for the life of the process. They now call a start
hook, `sparkles::threads::set_start_hook`, through which the server moves them to every
CPU, as do the engine's other long-lived workers, the text index's checkpoint ticker and
recovery workers, the vector catch-up worker, the workers of incremental views and the
server's validation pool. A Tantivy writer starts its workers from the thread that opens
or commits it, so the engine runs the hook on that thread first. The query pool keeps its
size.

Five alternating pairs of the `scripts/bench.sh` mixed load on atlas with `f167fc8f`
answered a median of 2,358.9 reads a second with the new default against 2,365.2 with
`--request-cpus all`, between 0.993 and 1.053 of them in each pair. Writes had medians of
363.9 and 286.0 a second. The writer's commits took about 2.4 ms in some runs and 3.2 to
3.9 ms in others under either placement, so the higher write median is not a gain of the
placement. Over three rounds of the harness, sixteen readers answered 2,381.3 reads and
366.0 writes a second against 2,367.4 and 361.2, and four readers 1,019.1 reads a second
against 976.5. With one client, the BSBM BI harness of item 449 gave `q3` a median of
18.59 ms against 27.78 ms with every CPU, and 18.64 ms with item 449's build, and the
third `q3` instance took 22.2 to 23.5 ms in each process. The [run
record](../benchmarks/writes/runs/2026-11-02-hybrid-mixed-atlas/README.md) gives every
table. Request placement on hybrid processors other than the i5-13500, and threads that
other code starts from a request thread on the performance cores, remain under item 576.

### Query layout after the classification batch

Item 733's pinned forge comparison reproduces the warm `regex-iri` loss between
`ae8a6cd5` and `5b0acdf9` at 1.062 of the base's server time over eight rounds
in each variant order. Its 95% interval is 1.061 to 1.063, and the same-binary
control reads 1.001. Both builds execute 75.202 million user instructions per
HTTP request. The slower build takes 1.059 times the cycles, without an
established rise in generic cache misses.

The cached build at `4ab93ecb`, after the EL and UI merges, reads 0.999 of the
base. The only production changes between that midpoint and the end are
`e951e2c3`'s classifier work and the ontology limit initializer. The other
changes touch tests, workflows and documentation. None changes the query path.
The six measured queries have the same answers and plans, after timings and
random internal aggregate names are normalized. Four selected hot regex and
key-filter functions retain their machine instructions and change their
linked addresses.

The same initial comparison gives `exists-join` a ratio of 1.0248, with a 95%
interval of 1.0234 to 1.0271. The later six-query comparison retains that cost,
with the original candidate at 1.0244, an interval of 1.0237 to 1.0252, and the
rebuilt classifier merge at 1.0241, an interval of 1.0237 to 1.0245.

The initial `lang-filter` ratio is 1.0036, with an interval of 1.0013 to 1.0061.
The later original candidate reads 1.0009, with an interval of 0.9993 to 1.0027,
which does not establish that small increase. The rebuilt classifier merge
reads 1.0023, with an interval of 1.0008 to 1.0037. Both the persistent
`exists-join` cost and the qualified `lang-filter` observations stay in the
same roadmap follow-up as regex.

These results support a layout explanation without additional query work.
They do not isolate a particular cache conflict or branch alias. A later
compiler-matched rebuild of `e951e2c3` retains the same selected hot instructions
and request counts. Its six-query comparison reads 1.014 of the base, against
1.015 for the original candidate, while the unchanged base itself takes longer
than in the initial run. The later checks therefore do not establish a stable
six-percent latency change at that merge. The responsible cache or process
state remains open. The small
`types-grouped` loss does not recur with this diagnostic's Python HTTP client.
Item 733's diagnosis makes no engine change and does not repair the remaining
regex cost, whose recovery stays in the roadmap. The
[manual report and raw records](../benchmarks/synthetic/runs/2026-11-04-item733-layout-forge/README.md)
identify the binaries, host, protocol, counter checks and limitations.

### Changed-store reads and the write rows

The changed-store `two-hop-count` loss came from the parallel block reads. Before this
change, `Snapshot::par_blocks_in_ranges` gave up whenever the delta had a key in a range,
and its callers then read the whole range in order with the delta merged in. On a store
with 5,000 uncompacted commits, the runs of `foaf:knows` in both sorted orders were
therefore read one block after another. On `atlas`, with other work on the host, this took
the query's server time from about 3 ms on the loaded store to 7.1 to 10.7 ms. The reads
now merge the delta keys of each changed block into a copy of the columns they need and keep their parallel pieces. A first
version that called the reader once for each run between two delta keys spent most of its
time allocating and scheduling those pieces and took 5.4 to 6.1 ms. The copy takes 4.0 to
4.2 ms. A read whose ranges hold more than 65,536 delta keys keeps the ordered merge,
because the copies are not charged to the query's memory budget.

On forge, `two-hop-count` on the changed 1.05M store went from 8.16 to 6.21 ms through
`curl`, against Fluree's recorded 7.8 ms, and on the changed 10.5M store from 35.8 to
21.6 ms. `contains` and `regex-iri` on the changed stores became 14% to 15% faster at 1.05M and
44% to 46% faster at 10.5M. A Namespace screen of the loaded store had a geometric mean
of 1.019 for server time and 0.978 for client time, and its rerun left only
`predicate-counts`, at 11 against 12 µs, at a ratio of 1.10. That query does not read
index blocks in parallel, and on `atlas` `star-join` and `predicate-counts` kept their
times, which the access log there records to 10 µs. Item 585 checks the flag on
the benchmark host. The [atlas record](../benchmarks/writes/runs/2026-11-02-changed-reads-and-placement-atlas/README.md) has the server
times, and the forge [run record](../benchmarks/writes/runs/2026-11-02-competitive-writes-forge/README.md)
has every sample and answer fingerprint.

The same runs refreshed the write rows against Oxigraph after items 501 and 502. The churn
of 5,000 commits ran at 778 and 935 commits/s against Oxigraph's 809 and 744 at 1.05M, and
at 681 and 684 at 10.5M against Oxigraph's recorded 715. The single-commit latency through
`curl` was within 10% of Oxigraph in three of four runs at 1.05M and 1.41× in one, whose
Sparkles samples all took 5.0 to 5.3 ms. Under 16 unpaced readers, Sparkles committed 246
and 252 writes/s at 1.05M and 211 at 10.5M, against Oxigraph's 1,264 and 1,277 and its
recorded 565, while serving 2,101 and 2,198 reads/s against 12 and 16. The default
placement of request threads on the performance cores of a hybrid processor costs part
of that write rate. On `atlas`, five alternating pairs of runs gave 195 to 253 writes/s
with it and 279 to 367 without it, as the [atlas record](../benchmarks/writes/runs/2026-11-02-changed-reads-and-placement-atlas/README.md)
shows. Item 583 then made the placement depend on load, as the next section describes.

A [WatDiv rerun](../benchmarks/watdiv/runs/2026-11-02-l1-rerun-forge/README.md) of L1, L3
and S7 in three rounds gave Sparkles the lower mean on L1-1 in every round, by 0.005 to 0.146
ms, which is within the 0.2 ms that an instance's mean varies between rounds, and on all
three templates in every round. The 11% `L1-1` loss of the full run did not recur. A Sparkles server
spends about 0.29 ms on that instance.

### Rewrite gates

Roadmap items 469 to 473 add the performance gates that the engine rewrites of items 453
and 455 must pass, as the first phase of item 452's workstream.
[BENCHMARKING.md](../BENCHMARKING.md#rewrite-gates) describes each gate's task, host and
threshold, and `scripts/bench-gate.py compare` checks a candidate's gate record against
the recorded baseline.

Item 469 adds `mise run bench:executors`, which runs the 31 queries of `scripts/bench.sh`
with eager and streaming execution at 1.05M and 10.5M triples, with 12 threads and with
one, on one host and one shared store, and checks that both modes return the same
answers. The roadmap item named 33 queries, and the suite holds 31. On forge both modes
agreed on every query, and every timed answer was checked. With 12 threads streaming
execution was slower end to end by a geometric mean of 23% at 1.05M triples and 15% at
10.5M, while the execution times of the two modes were within a few percent. The
difference comes mostly from a fixed cost of about 0.3 ms per streamed response and from
writing large answers, which item 534 investigates. The
[baseline](../benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) is the oracle
of item 453, which takes the faster mode of each query.

Item 470 runs the W3C query evaluation suites with `execution=streaming`. All SPARQL
1.0, 1.1 and 1.2 query evaluation tests, Jena's CDT tests and ARQ's property function
tests pass in that mode with the default run's known-failure lists. The SPARQL suites
need no eager fallback, while 30 CDT queries and 24 property function queries hold an
operator that runs eagerly on first demand. The tests run in CI as part of `mise run
test` and cost about ten seconds more than the cursor pass at the same batch size that
they replace. The [baseline](../benchmarks/engine/RESULTS.md#w3c-suites-under-streaming-execution)
keeps the counts.

Item 472 adds `mise run bench:reasoning-latency`, which times the 14 LUBM queries on 10
LUBM-style universities over materialized rdfs and owl-rl inferences, derivation on
demand with and without cached tables, and RDFS on read, after it checks every mode's
answers against the materialized ones. On forge every answer matched. Derivation on
demand with the rdfs profile took about 44 ms per query without cached tables, and RDFS
on read stayed within a few milliseconds except on broad classes. Under owl-rl every
query took about two seconds on demand, cached or not, which is far above F17's earlier
measurement and which item 532 investigates. Item 533 adds item 190's
equality-stage fixtures. The
[baseline](../benchmarks/reasoning/RESULTS.md#query-time-reasoning-latency) keeps every
sample and answer fingerprint.

Item 471 makes `crates/sparkles-incremental/tests/incr_bench.rs` the task `mise run bench:incr`,
which runs every incremental-view benchmark in five processes and records each value's
median and range. Outside the timed intervals it checks every view's rows against its
query evaluated again, and the commit path against the writes it made. On forge a pass
after one commit took 0.008 to 0.2 ms against 0.4 to 9.5 ms for the query. The commit
timings switch between about 0.25 and 1.6 ms from test to test, as item 265 found, so they
guard only against a slowdown that every process shows. The
[baseline](../benchmarks/writes/RESULTS.md#incremental-view-gate-baseline) keeps every
value and answer fingerprint.

Item 473 adds `mise run bench:insn`, which counts the user-space instructions of the
front-coded and FSST vocabulary readers and of opening a store with and without 2,000
commits in its WAL, so that the reader changes of item 455 can be checked below timing
noise. Each case checks its result against one computed another way and fails when other
threads of the process use more than 20 ms of CPU time while it runs, since moved work
would otherwise look like a saving. On forge the counts of one process repeated to within a
tenth of a percent except for the small vocabulary opens, which varied by up to 5%, and
the full front-coded scan moved by up to 11% between processes, so the gate compares
ranges over five processes. Replay cost about 32,000
instructions per commit. The
[baseline](../benchmarks/engine/RESULTS.md#instruction-counts-of-vocabulary-scans-and-wal-replay)
keeps every count.

### OWL 2 RL reference engine

Roadmap item 791 adds Nemo 0.10.1, the Datalog engine of TU Dresden, as the reference for
the `owl-rl` materialization, with the [methodology](../benchmarks/reasoning/README.md#the-owl-2-rl-reference)
in the reasoning benchmark. Nemo is licensed under Apache-2.0 or MIT, and `nix/reasoners`
packages its release binaries for Linux and Apple silicon by the SHA-256 sums that the
release publishes. The check of RDFox's evaluation agreement found that a free
evaluation key needs a request to its vendor, and that publishing benchmark results
needs an application at least 30 days in advance and the vendor's approval to name the
product. Under the second rule of §4 RDFox is not run, and would be reconsidered only
if Nemo proved inadequate and written permission to publish named results were obtained
(see the [reasoning methodology](../benchmarks/reasoning/README.md#the-owl-2-rl-reference)).

`scripts/rl-reference/owl2rl.rls` writes the OWL 2 RL/RDF rules of OWL 2 Profiles section
4.3 for Nemo from the recommendation's tables. `sparkles-extensions.rls` restates the
additions of Sparkles' rule set, which section 4.3 permits, for a comparison of whole
closures. On LUBM(1), OWL2Bench(1) and the premises of the 66 W3C OWL 2 RL test cases
that have an RDF/XML premise and no imports, the derived graphs of Sparkles and of the aligned program are equal
triple for triple, and every triple of the W3C program alone is in Sparkles' closure. The
[results](../benchmarks/reasoning/RESULTS.md#owl-2-rl-reference-agreement) give the
counts. Nemo evaluates its rules on one thread and has no incremental maintenance, so the
incremental runs compare Sparkles' maintenance with Nemo's full run on the changed data.
[Full materialization times](../benchmarks/reasoning/RESULTS.md#against-nemo) on a
benchmark worker are published for LUBM(10), LUBM(100) and OWL2Bench(1) and (5). The run
on the benchmark host, the other OWL2Bench scales and the incremental runs remain under
item 791.

### Scope changes

**Further engines for comparison.** The second rule in §4 left commercial editions out of scope and did not run an engine whose terms forbid publishing results. Comparisons with Virtuoso Open Source and GraphDB Free, with Blazegraph at low priority, and with RDFox and Stardog after a check of their licenses for benchmark-publication clauses, are now planned under [ROADMAP](../ROADMAP.md) item 452 in this spec's Roadmap follow-ups. A measurement stays private when publication is forbidden.

**Continuous benchmarking and a hosted dashboard.** The non-goals in §1 and the rejected alternative in §15 excluded benchmarking on every pull request and a hosted dashboard service. Both are now planned under item 452 in this spec's Roadmap follow-ups.

### Roadmap follow-ups

#### Benchmark gates and competitive coverage workstream

These phases belong to [ROADMAP](../ROADMAP.md) item 452, the benchmark gates and competitive coverage workstream. Each phase gets its own numbered item when it is ready to start.

**Performance gates before the engine rewrites.** Add a forge-pinned eager-against-cursor matrix of the 33 synthetic queries at 1.05M and 10.5M with 12 threads and one, the W3C suites under execution=streaming, `incr_bench.rs` as a mise task, a demand and RDFS-on-read latency benchmark, and an instruction-count screen for vocabulary scans and WAL replay. Several areas the unification touches have no performance gate. This is stage 0 of the architecture sequence. It depends on items 1 and 190. Roadmap items 469, 470, 471, 472 and 473 hold this phase.

**Reasoning benchmark suite against RDFox, Nemo, VLog, GraphDB, ELK and Konclude.** Add LUBM-1000 and 8000 under OWL RL with UBA data, UOBM, Claros and Claros-LE, Reactome, ChEMBL, UniProt, DBpedia with its ontology, OWL2Bench at 5 to 200, ORE, SNOMED, GO, the RDFox incremental methodology including sameAs deletes, ChaseBench and a query-time reasoning comparison. None of UOBM, Claros, Reactome, ChEMBL, SNOMED or ORE appears in the docs or X06. Query-time reasoning has no peer comparison. It depends on item 1.

**Remaining recorded competitive losses.** Profile and close the cold small scans at 1.05M where Fluree leads by 1.17–3.0× and DBpedia cold `outlink-classes-2` (QLever 1.25×). It depends on item 4.

**BSBM Explore multi-client throughput gap.** Find why Fluree's driver throughput is two to three times Sparkles' at 1, 4 and 16 clients, separating its answer differences from real per-mix cost. The cell is unranked because Fluree's q8, q11 and q12 answers differ, so the losses table omits a large concurrency signal. It depends on item 1.

**BSBM BI driver completion.** Make the BI driver finish. Fix the generated `q6` that needs 200,003,584 intermediate rows and the `q4` and `q2` pool pressure, and do it before item 1 reruns the cells. Sparkles fails all three BI cells and reaches the wall limit after 218 of 500 mixes, and item 1 only reruns them. It depends on items 7 and 93.

**Long write and compaction comparison across engines.** Run the built `bench-longwrite` harness for an hour per engine and four hours for Sparkles, with durability classes and post-SIGKILL checks. Only one-minute smoke runs exist, and item 14's adaptive policy depends on these measurements. It depends on items 1 and 290.

**Virtuoso Open Source and GraphDB Free comparisons.** Add Virtuoso Open Source and GraphDB Free to the benchmark peers, with Blazegraph at low priority. These are the engines users most often compare against.

**Billion-scale benchmarks.** Build Wikidata truthy and full, UniProt and PubChem through the dataset manager's recipes and record build memory and time, vocabulary at 10B+ terms, cold queries and update cost. The largest measured dataset is 1.24B triples. X06 Phase 3 already specifies a Wikidata query-log replay above 1.24B under item 1, and catalog recipes make the loads repeatable. It depends on items 1, 4 and 6.

**Independent answer oracles for open disagreements.** Add data-derived oracles for BSBM BI q3 and q8 and DBpedia `births-by-decade`, and check LUBM against published reference counts. Majority agreement is the only check on these cells. It depends on item 1.

**Memory-estimate accuracy audit.** Compare `meta.memory.peakBytes` with sampled RSS and allocator counters per operator class, then correct the estimates or add an overhead factor, and decide whether update peaks are observed. Budgets, the server pool and admission rest on the estimate, and C01's trigger for allocator accounting has never been tested. It depends on item 88.

**Backup and restore measurements at scale.** Measure backup and restore on S3 and MinIO, cold, larger than memory, after compaction and with 10,000 backups. Also measure update throughput during a backup against F05's 90% target. The only numbers are local, warm and 10.5M quads. It depends on item 61.

**Spatial peer comparison.** Run the GeoSPARQL Compliance Benchmark and `gen-geo.py` queries against Jena GeoSPARQL Fuseki and QLever, and add an OSM extract with large spatial self-joins. `BENCHMARKS.md` marks spatial work unmeasured against peers, and G01 expects to lose huge self-joins without evidence. It depends on items 1 and 24.

**Vector recall-throughput comparison.** Add an ANN-Benchmarks-style lane with recall@10 against ground truth and QPS at 1 and 16 clients against USearch, Qdrant and pgvector. Vector search is central to agent memory and only Sparkles-only numbers exist. It depends on items 1, 34 and 82.

**Remaining standard-suite workloads.** Add the BSBM Explore-and-Update mix, SP²Bench at 100M and WatDiv stress testing. Peers publish these workloads, and the reference README lists them as not covered. It depends on item 1.

**Hardware matrix on aarch64 and network block storage.** Publish standard-suite tables on an aarch64 server and cold-mode tables on network block storage. Embedded and edge users run on ARM, and cloud disks change cold-read behaviour. It depends on item 1.

**Benchmark harness CI smoke and scheduled refresh.** Run the `ANSWERS_ONLY` smoke at the smallest scale in CI and automate the standard and full refreshes with `bench-regressions.py compare` as the gate. Harness breakage is found only by hand at refresh time. It depends on items 1 and 399.

**Encryption overhead measurements and gates.** Run F11 §10's encrypted suite, backup and restart measurements on forge and publish the cost beside the OS-encryption advice. The 10% and 30% gates of F11 §10 have no measurement behind them. It depends on items 1 and 65.

**Embedding pipeline and local-model evidence.** Measure backfill throughput, lag, WAL and history growth and write-latency effects with a hosted and a local provider. Compare the Candle runtime with TEI or fastembed and tune its CPU path. F08 was never measured against a real provider, and F12's numbers were taken under load. It depends on items 26 and 41.

**Explore overview and facets at scale.** Measure the class overview, group opening and the facets route at 100M and billion scale and near the facets' 1M cap. Share the repeated query-set run between counts. U06 promises any size but was measured at 10.5M, and the facets route was never measured near its cap. It depends on items 1, 4 and 29.

**Continuous per-PR benchmarking and a hosted dashboard.** Run a fixed benchmark screen on each pull request and publish the history on a dashboard. Regressions are found per change instead of per batch.

**RDFox and Stardog comparisons after a licence check.** Check the RDFox and Stardog licences for benchmark-publication clauses, then compare against them, and keep the measurement private if publishing is forbidden. Both are leading commercial reasoning and graph engines.

**LDBC SNB workload in SPARQL against property-graph peers.** Write SPARQL versions of SNB Interactive and BI at SF1 and SF10 and compare with Neo4j CE, Memgraph and Kùzu where licences allow. It depends on items 1 and 20.

**Quiet-host baselines for small surfaces.** Record release-build measurements for `sparkles convert`, the SERVICE enhancer and its bulk VALUES form, `sparkles-client`, and the JVM `update-modify` and eager `NOW()` paths. These surfaces have only debug-build, loaded-host or no measurements.

**Formatter and linter benchmark record.** Run `sparkles-fmt` benches against X02 §8's targets and the linter's sub-millisecond claim and publish them. The X02 and X04 targets have no recorded measurement.

**Node event-loop and concurrency acceptance.** Publish P05 §11.1's T1, T4, T5 and T7 rows, covering event-loop delay under eight queries and concurrent loops against the server. The package claims to keep the event loop free with no published evidence. It depends on items 33 and 329.

**Forge confirmation of time-slider costs.** Rerun U01 A15 time-lapse frame time and the grouped-diff cost on forge. The numbers behind item 104 still await a forge confirmation.

**Loader format coverage for peers.** Measure RDF Thrift, RDF Protobuf, TriX and RDF/JSON loads for Jena and Oxigraph where they support them. The loading table leaves these peer cells unmeasured. It depends on item 1.

**ShEx validation performance gap.** Profile and close the full-validation cost of 3.4 times SHACL in parallel and 2.3 times sequentially, and re-measure persisted-typing restarts. It depends on item 54.

### Retained-memory and optional-feature comparison

The matched `765fc956` and `6e696f22` comparison preserves the Namespace screen and
rerun separately from both source orders and the same-baseline tiny control on forge.
The [manual report](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#retained-memory-and-optional-feature-comparison)
retains the surviving flag, complete execution and HTTP-wall statistics, reference
answer limits and process spreads. Item 759 covers every positive and tiny lead,
without replacing earlier follow-ups or establishing a cost’s cause. Item 760 covers
retaining the normal gate’s actual per-case JUnit before target cleanup. Neither
follow-up completes the broader benchmark refresh.

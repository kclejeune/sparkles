# Running benchmarks

Measuring Sparkles covers host selection, pinned comparison engines, release build settings, and the benchmark scripts. Related pages cover other parts of the workflow:

- [BENCHMARKS.md](BENCHMARKS.md) summarizes published headline results.
- [Reference setup and methodology](benchmarks/reference/README.md) defines shared hardware, timing boundaries, answer checks, and exclusions.
- [Benchmark index](benchmarks/README.md) catalogs every workload's methodology and results.
- [PERFORMANCE-EXPERIMENTS.md](PERFORMANCE-EXPERIMENTS.md) records measured optimizations that were not kept.
- [DEVELOPMENT.md](DEVELOPMENT.md) covers building and testing.

* [Publishing and verifying records](#publishing-and-verifying-records)
* [Choosing a host](#choosing-a-host)
  * [Instruction counts before timing](#instruction-counts-before-timing)
* [Pinned comparison engines](#pinned-comparison-engines)
* [Release build settings](#release-build-settings)
* [Benchmark scripts](#benchmark-scripts)

## Publishing and verifying records

Manual result reports live alongside generated [synthetic record tables and charts](benchmarks/synthetic/RECORDS.md) rendered from explicit source selections. Run `python3 scripts/bench-docs.py --check` to verify every retained source hash and confirm that generated files match their selected records. Run the script without `--check` to regenerate only those outputs; both modes refuse a modified raw record.

To publish a new run, store the original JSON and manifest under `<workload>/runs/<run-id>/` using the SHA-256 of the raw bytes as the run ID. Register its content hash and context in `RUNS.json`, and select it in `report.json` after verifying host, revisions, timing, durability, and answer checks against the [reference methodology](benchmarks/reference/README.md). The renderer supports only single-client warm query records and does not convert other assessment formats.

## Choosing a host

Use local hosts for builds and validation first, with Boat for overflow and isolation ([remote executors](DEVELOPMENT.md#remote-executors)), keeping benchmark workers free for measurements. Keep each A/B comparison on one host with matching tools and configuration, retain host identity with the results, and never compare timings across providers.

| Host | Use | Basis |
|---|---|---|
| Boat worker (`mise run bench:remote --executor boat:bx_ID A B`) | Quick approximate A/B checks for changes of about 10% or more. | Shared virtual machines vary too much between server processes for a final verdict. |
| Dedicated Intel Core i5-13500 host | Batch query screens, effects under 5%, queries under 0.3 ms, and codegen-sensitive changes. | Published numbers come from this microarchitecture, where CPU loop scheduling decides small effects. |
| Reference benchmark host (Intel Core i5-13500, 16 GiB RAM, NVMe SSD) | Published reference tables and baseline records. | Main comparison tables use this host and preserve each run's environment. |
| Intel Core i7-12800H workstation (32 GiB RAM) | Separately qualified recovery of memory-heavy queries. | Run each engine alone, record power state, and never compute cross-host latency ratios. |

CPU microarchitecture changes relative outcomes. A merge-join zipper fix made `optional-count` 28.5% faster and `minus` 31.9% faster at 1.05M triples on an Intel Core i5-13500 host, while the same comparison measured -1.0% and -1.8% on Namespace (the regression it fixed measured +15% vs +1.0%).

### Isolation and build hygiene

- **Exclusive execution:** move builds and other benchmarks off the Intel host before timing, run `fstrim` before load or write batches, and stop each server by PID or port before starting the next. An untrimmed SSD stalls writes and slows cold reads.
- **Matching compilers:** build both sides of an A/B inside `nix develop` with the same C and Rust compilers, because the C compiler builds `mimalloc` and affects every request. A binary built outside the shell with GCC 16.2 and Clang 21 ran 11 to 33 thousand fewer instructions per request than the same source built in the shell. `scripts/bench-remote.sh` reads `.comment` sections and rejects mismatched compilers (`readelf -p .comment` inspects them manually).
- **Deterministic codegen:** build timed binaries with `MBX_LEARNED_INCREMENTAL=false` (which `scripts/screen-build.sh` sets). Boxington's learned incremental reuse once produced a 2% smaller `.text` section that ran 12% to 19% slower on identical source.
- **Code placement controls:** unrelated changes can shift linked query code. Compare both variant orders, include a same-binary control, and count user instructions and cycles before blaming execution work; the [classification-batch diagnostic](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/synthetic/RESULTS.md#query-layout-after-the-classification-batch) archives one such case.
- **Server ports:** keep server ports below the kernel ephemeral range (default `32768` to `60999` in `/proc/sys/net/ipv4/ip_local_port_range`). A client connection that binds a server port leaves it in `TIME-WAIT` for 60 s even with `SO_REUSEADDR`; harness scripts warn on ports inside that range.

### Instruction counts before timing

Query-code changes are screened by counting user-space instructions per request on a build host before booking Intel timing. `mise run bench:request-insn BASE_BIN TIP_BIN` runs `scripts/request-insn.py`, serving both builds from one store in fresh processes across A,B,B,A rounds with the server on one performance core, the client on another, one Rayon thread, and idle-priority spinners on both cores.

Performance counters open on the server before startup to cover every spawned thread. For each query and execution mode, the script reports instructions per request, the median per-round ratio with a 95% bootstrap interval, process spread, CPU-time ratio, and context switches per request. It verifies answers, rejects multiplexed counters or missed threads, and checks an idle window so background work stays out of per-request counts.

#### Host noise floors

A-against-A runs on the 1.05M-triple store establish each screening host's noise floor:

- **Intel Core Ultra X7 358H build host:** two 8-round runs of 50 requests (one single-binary, one cross-built across hosts) kept intervals within 0.49% of 1 below 2 million instructions per request (one exception at 1.07%) and within 0.17% at or above 2 million (most within 0.04%), with up to 4.1% spread across processes on small queries. Queries flag outside $1 \pm 1\%$ below 2 million instructions or $1 \pm 0.25\%$ at or above 2 million; a lone small-query flag near the threshold reruns with more rounds.
- **Intel Core i7-12800H workstation:** two runs of 4 and 8 rounds (50 requests each under eager and streaming modes) kept intervals within 1.6% below 2 million instructions and within 0.32% at or above 2 million. Queries flag outside $1 \pm 2\%$ below 2 million or $1 \pm 0.4\%$ at or above 2 million. Because `mise run bench:request-insn` forwards only `--threshold` (default `1.0`) and omits `--large-threshold`, invoke `python3 scripts/request-insn.py run` directly (or re-summarize with `python3 scripts/request-insn.py summarize <out>`) with `--threshold 2 --large-threshold 0.4` on this workstation. Automatic execution streams every query, so its counts track the cursor executor.

#### Resolution limits and when to time

Instruction counts decide whether to book elapsed-time runs; they do not size timing effects. Contention, cache misses, dependent divisions, and memory stalls can raise latency with flat instruction counts. Because `kernel.perf_event_paranoid` is 2 on build hosts, counts cover user space only and miss system calls, futex waits, and page faults.

Counts also cover the entire HTTP request, so response serialization often dwarfs the execution gated by the [Intel rule](specs/X14-unified-executor/PLAN.md#the-intel-rule). Multiplying the noise floor by request CPU time gives the smallest change visible in counts. On the Intel Core Ultra X7 358H host, resolution is 1.4 to 5.4 µs for every matrix query under 0.3 ms (above the 0.5 µs Intel rule), including a 1,000-row `LIMIT` scan at 2.2 µs under streaming. Resolution is 135 µs for the root scan (0.1 ms execution), 1 ms for `export-500k` (0.6 ms execution), and 59 µs for streaming `optional-chain` (vs 48 µs = 2% execution); the remaining 49 of 76 query-mode cells resolve within 2% of execution time.

Counts alone suffice to skip Intel timing only when a change adds or removes computation on already-read data, reaches no query under 0.3 ms, stays within the floor on every reachable query and mode, and every reachable query resolves within 2% of execution time. Any remaining cycle-only cost then goes to the batch screen (10% threshold) and post-push checks on the reference host. Intel timing is required for:

- any count flag, or a split query still flagged when rerun under explicit modes;
- any reachable query under 0.3 ms or unable to resolve within its gate;
- changes to memory charging, budgets, allocation, atomics, locks, channels, thread hand-offs, system calls, or the response path;
- changes to memory or cache layout, touched data, code generation, or concurrency.

The script exits `0` when all queries stay within the floor, `2` when any query flags or splits, and `1` on an unusable run (fewer than three complete rounds, partial counter window, or answer mismatch). Both binaries are copied into the run directory before startup so rebuilds cannot disturb epochs. Both builds must come from one host with the same compilers, as for timing, even though identical source built on the two screening hosts counted identically within the floor. See [per-request instruction counts](benchmarks/engine/RESULTS.md#per-request-instruction-counts) for retained counts, hashes, and queries.

## Pinned comparison engines

The Nix flake exposes `apache-jena`, `apache-jena-fuseki`, `qlever`, `oxigraph`, `fluree`, and the combined `benchmark-engines` output. Build them ahead of timed runs so cache misses or compile errors cannot interrupt measurements.

```sh
nix build .#benchmark-engines
nix build .#qlever .#fluree
```

### Binary cache and versions

The Nix workflow builds comparison engines, `watdiv-gen`, `sp2b-gen`, and the harness tools listed in `nix/benchmark-tools.nix`, pushing them to `https://cache.kclj.io`. Unattended hosts should add it as an extra substituter with public key `cache.kclj.io-1:StGAmbogIZLS5IAQD2IQCbbmIjv3Sq8rl/AVEw4Sy7s=` (or enable `accept-flake-config = true`). A test in `scripts/bench-tests` fails if a runner resolves an uncached package.

- **Pinned servers:** Jena 6.2.0, Fuseki 5.1.0, QLever 0.5.48, and Oxigraph 0.5.11 come from the nixpkgs revision in `flake.lock`.
- **Fluree 4.2.2:** packaged in `nix/fluree.nix` from checksum-verified release archives (Linux binary patched for nixpkgs glibc; no Fluree source is read or built; Business Source License explicitly allowed). Archives exist for Linux x86-64, Linux ARM64, and macOS ARM64 (no macOS x86-64), so `benchmark-engines` includes Fluree on those three systems only.
- **QLever compiler pin:** locked nixpkgs builds QLever with GCC 15.3 because GCC 16 rejects `range-v3`'s late `enable_borrowed_range` specialization for `std::string_view`. [Upstream nixpkgs](https://github.com/NixOS/nixpkgs/blob/nixos-unstable/pkgs/by-name/ql/qlever/package.nix) packages QLever 0.6.0 with a [range-v3 patch](https://github.com/NixOS/nixpkgs/blob/nixos-unstable/pkgs/by-name/ql/qlever/fix-range-v3-borrowed-range-instantiation.patch) and disables `-Wmaybe-uninitialized` for a GCC 16 ICE; lock updates should preserve those fixes and rebuild QLever before refreshing results.
- **Language bindings:** Python (`pyoxigraph`, `rdflib`) pins hashes in `scripts/bench-bindings/python/requirements.txt`; Node.js (Oxigraph JS, N3.js, Comunica) locks integrity hashes in `scripts/bench-bindings/node/package-lock.json` via `npm ci`; JVM uses `jvm/gradle/libs.versions.toml` with Gradle dependency verification. The JVM `sparql-initial-binding` case requires Jena 5 and calls the removed builder via cached reflection so the driver still compiles on Jena 6 (requesting it on Jena 6 fails before loading).

### Executable resolution and Hyperfine

HTTP runners resolve engines from flake outputs rather than `PATH` or the host nixpkgs registry, creating GC roots in each run's `gcroots/` directory. Explicit overrides include `TDBLOADER`, `FUSEKI`, `QINDEX`, `QSERVER`, `OXIGRAPH`, `FLUREE`, `XLOADER` (billion-triple loader), and `JAVA` (RDFS oracle). `FLUREE_VERSION` without `FLUREE` must match the packaged version, and Jena wrappers clear `JAVA_HOME` to use the packaged JDK.

Timing runners require `hyperfine` on `PATH` (mise pins 2.0.0; locked nixpkgs is older and unused), or an absolute path in `HYPERFINE`. Non-timing steps (long-write runner, billion-triple load) skip resolving it, while geospatial, vector, and SHACL write runners call `hyperfine` on `PATH` directly. The manifest records the timer version in `hyperfine`.

Every runner except vector (`-N`) passes `--shell=sh` so Hyperfine 1 and Hyperfine 2 both run via `sh` and subtract shell startup time identically. `scripts/bench_hyperfine.py` parses both JSON schemas (refusing unknown `schema_version`), normalizes `--command-name` (`name` in v2, `command` in v1), writes merged `<query>.json` files in Hyperfine 1 layout with `hyperfine_version`, and leaves raw records under `docs/benchmarks` untouched.

## Release build settings

Release builds compile `sparkles-core` and `sparkles-owl` with one codegen unit (`codegen-units = 1`) and all other crates with four. With four units, unrelated edits shifted function placement and hot-loop inlining across units.

- **Engine crate (`sparkles-core`):** a `SERVICE`-only edit once added 4.5% instructions per request to `expr-order-key`. One unit cut `expr-order-key` instructions by 6.4% on an Intel Core i5-13500 host and sped it up by 5.3% across 24 interleaved rounds on the reference host (12.72 vs 13.43 ms, non-overlapping round ranges), while `exists-join`, `star-join`, and `employee-docs` moved 2% or less. A release rebuild after editing `sparkles-core` takes about 35 s longer (2m37s vs 2m02s with 6 jobs). A Namespace screen was inconclusive (0.997 server geomean, 9% to 32% swing on sub-2 ms queries), so the pinned Intel check decided it.
- **`order-by-full` tradeoff:** the one query slowed by one unit runs identical instruction counts (26.67 billion/request at 10.5M) with 0.8% longer server time across 12 rounds (679.6 vs 674.1 ms, slower every round) and unchanged client time (1250.4 vs 1250.5 ms), a small layout effect accepted for the `expr-order-key` gain.
- **Generic serializer placement:** generic functions instantiated in `sparkles-server` inherit its four units and shift with server edits, which once added 6% to 13% client time to 10.5M `optional-chain` within 1.7% instructions. Eager and cursor result writers therefore write into an engine-owned buffer and flush 8 KiB chunks to the server writer.
- **OWL crate (`sparkles-owl`):** with four units, unrelated edits moved classifier index times by up to 7%. One unit with per-rule-set saturation workers speeds up single-threaded `ore_ont_3836` by 2.8% (3.8% fewer instructions), `ore_ont_13482` by 3.8%, ChEBI lite by 1.9%, and GO within 1% ([EL code-layout results](https://github.com/kclejeune/sparkles/blob/516bb77459c0c38b1a68622f283c4632fbea6b3c/docs/benchmarks/el-classification/RESULTS.md#code-layout)). Crate builds take 25 to 27 s instead of 9 to 12 s (`sparkles-server` total build stays flat at 713.5 vs 711.7 s; `el_classify` takes 46 vs 21 s).

## Benchmark scripts

### Engine comparison

`scripts/bench.sh` (`mise run bench [people] [workdir]`) compares Sparkles, Jena Fuseki, QLever, Fluree, and Oxigraph over HTTP. The `--mode` flag (or `MODE` environment variable for the script directly) chooses the workload:

```sh
mise run bench 100000 .artifacts/bench                   # load, queries and memory
mise run bench 100000 .artifacts/bench --mode updates    # queries after 5,000 commits
mise run bench 100000 .artifacts/bench --mode mixed      # concurrent readers and one writer
mise run bench 100000 .artifacts/bench --mode cold       # restart with evicted page cache per query
```

- **Default mode:** loads every engine under GNU `time` (recording peak RSS and index disk size), then runs one server alone at a time to check answers into `answers.json`, time each query, a single-triple update, and 16-client throughput, and stop the server. The harness records RSS 2 s after startup, after one full query pass, after the run, during peak throughput, and per-query peak rises via `/proc/<pid>/clear_refs` (plus Sparkles decoded-block cache size from `/$/stats`) into `results/mem.json` and `results/summary.md`.
- **`updates` mode:** copies every engine's store to `scratch/` and sends the same 5,000 single-triple commits (`--churn`, ~70% inserts of `foaf:knows`, types, and tags; ~30% deletes of `foaf:knows`, `foaf:name`, and `rdf:type`), generated deterministically by `scripts/bench-writes.py`. Commit rate and latency go to `churn.json`, and post-churn queries, answer checks, and memory readings run in the same server process (because QLever keeps updates in memory) into `results-updates/`. Sparkles stays uncompacted because 5,000 commits remain below the 10,000-quad auto-compaction threshold.
- **`mixed` mode:** runs each engine alone on a fresh store copy for 30 s (`--mixed-seconds`) with 16 `star-join` clients via `oha` and one writer committing single-triple inserts unpaced or at `--write-rate`. Every request opens a new TCP connection because QLever stalls about 40 ms for delayed TCP ACKs on reused connections.
- **`cold` mode:** stops each engine before every query, evicts store files from the OS page cache with `posix_fadvise` (`POSIX_FADV_DONTNEED`), restarts the server, records startup time, and times one query (median of 3 runs via `--cold-runs`).

Scratch copies are removed at completion unless `KEEP_SCRATCH=1` is set. Servers listen on five ports from `--port-base` (default `3931`), waiting up to 75 s (`PORT_WAIT`) and refusing busy ports. Results merge per engine so `--engines qlever` refreshes one peer. Set `SERVER_MEM_MAX` (such as `12G`) to cap each server in a swapless systemd scope so an OOM kills only that engine and records its remaining queries as errors.

### Full-text search

`scripts/bench-text.sh` (`mise run bench:text [people] [workdir]`) compares BM25 search on the synthetic dataset across Sparkles (`text:query`), Jena Fuseki (TDB2 + Lucene `jena-text`), and QLever (`ql:contains-word`). Fluree (JSON-LD-only full-text scoring) and Oxigraph (no full-text search) are excluded.

The script loads stores untimed, times text-index builds, and records index disk size. Sparkles and Jena index `foaf:name`, `ex:title`, and `rdfs:label`; QLever indexes all literals and joins on predicates. Seven queries are timed:

1. top 10 by score for a rare word;
2. top 10 by score for a common word;
3. count of all hits of the common word;
4. common-word hits joined with a structural pattern;
5. two words that must both occur;
6. common-word hits with highlighted literals (QLever returns plain literals, so only counts compare);
7. stemmed search in English titles (QLever matches the indexed word without stemming).

`scripts/bench-answers.py` checks hit counts and hit sets before timing without comparing score order. QLever builds with explicit scoring because BM25 and TF-IDF fail on language-tagged literals in 0.5.48. Query words tokenize identically across Lucene, Tantivy, and QLever; prefix queries are omitted because QLever emits one row per matching word rather than per literal. Output goes to `results/text-summary.md`; `DATA` reuses a `bench.sh` dataset, and `PORT_BASE` defaults to `3940`.

### DBpedia

`scripts/bench-billion.sh` (`mise run bench:billion [scale]`) benchmarks English DBpedia 2022.12.01 (generic, mappings, text, and ontology files; 1.24 billion lines listed with checksums in `scripts/bench-billion/dbpedia-2022.12.tsv`).

```sh
mise run bench:billion            # ~50M lines, Sparkles and QLever
mise run bench:billion 10m --no-cold --runs 3
mise run bench:billion 250m --engines "sparkles qlever oxigraph"
mise run bench:billion full       # all 1.24B lines
```

The first run downloads 12.7 GB into `.artifacts/bench-billion` (`--workdir`) and recompresses it as zstd N-Triples (+16 GB, no uncompressed copies). It drops 96,021 `images` lines with invalid `\n` escapes inside IRIs so every engine loads identical input; Sparkles uses `sparkles load --lenient` to keep IRIs containing `U+FFFD`, matching QLever, Jena, and lenient Oxigraph.

Sub-`full` scales hash subjects to keep nested slices with all triples per chosen subject (41.1M distinct triples at `50m`). Downloads, slices, and indexes are cached per scale (`--reload` rebuilds; `--steps load` or `--steps "queries report"` runs subsets). `scripts/bench-billion/instantiate.py` generates lookups and analytic queries from `10m` entities into `scripts/bench-billion/queries`.

The query phase checks answers with all servers running (`scripts/bench-answers.py`), stops them, and runs each engine alone through an untimed warm pass, Hyperfine warm timings, cold timings (`--no-cold` skips), and two 16-client queries with RSS sampling. `SERVER_MEM_MAX`, `CLIENT_CPU`, and `LOAD_TIMEOUT` (such as `4h`) enforce limits; incomplete Hyperfine files stay diagnostic and are excluded from records.

`--engines` also accepts `jena` (TDB2 `xloader` + Fuseki), `oxigraph`, and `fluree`. Because Fluree 4.2.2 fails on `.nt.zst` files larger than its chunk size, the load step splits input into whole-line chunks of at most 512 MB uncompressed (`FLUREE_PIECE`) outside the timer. Jena and Oxigraph fold distinct lexical forms of equal `xsd:float` literals (3 triples at `50m`), leaving `count-all` and `predicate-counts` without a majority answer.

### WatDiv

`scripts/bench-watdiv.sh` (`mise run bench:watdiv [scale] [workdir]`) runs all five HTTP engines on WatDiv v0.6 (20 templates across linear, star, snowflake, and complex joins; scale 1 $\approx$ 112k triples, default scale 100 = 11.0M / 10.9M distinct triples; default workdir `.artifacts/bench-watdiv`).

`scripts/bench-watdiv/watdiv.nix` builds the checksum-pinned C++ generator via Nix and patches it for a deterministic seed (`WATDIV_SEED=1`) and pinned word list. The harness keeps the first 5 distinct instances per template (`--instances`; complex templates have 1 instance each), checks all answers before timing, and writes template and category geometric means over mutually correct templates to `results/summary.md` plus per-instance details to `results/instances.md` (`ENGINES=""` generates data and queries only).

Publications using WatDiv must cite G. Aluç, O. Hartig, M. T. Özsu, and K. Daudjee, "Diversified Stress Testing of RDF Data Management Systems", ISWC 2014.

### Standard suites

`scripts/bench-sp2b.sh`, `scripts/bench-lubm.sh`, `scripts/bench-owl2bench.sh`, and `scripts/bench-bsbm.sh` (`mise run bench:sp2b`, `bench:lubm`, `bench:owl2bench`, `bench:bsbm`) share `scripts/bench-suite-lib.sh`. Each prepares pinned data and fixed queries, loads every engine, verifies answers with all servers running, then stops all servers and times one engine alone at a time into `results/manifest.json`, `results/record.json`, and `results/summary.md`.

```sh
# small setup checks
mise run bench:sp2b 50k
mise run bench:lubm 1
mise run bench:owl2bench 1
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 2000

# published comparison runs on the reference host
mise run bench:sp2b 10m --cold-runs 3
mise run bench:sp2b 100m --cold-runs 3
mise run bench:lubm 100 --cold-runs 3 --jena-reasoners "rdfs owl-mini"
mise run bench:owl2bench 10 --jena-reasoners "rdfs owl-micro owl-mini"
# RDFS materialization of LUBM(1000) alone
mise run bench:lubm 1000 target/lubm-1000 --engines "" --infer-profiles rdfs
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 10m
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 10m --usecase bi
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 100m
```

Published runs require a quiet host, matching `SERVER_MEM_MAX` across engines, and disk for five indexes (100M SP²Bench needs a 14 GB N-Triples file). Shared options match `bench.sh` (`ENGINES`, `QUERIES`, `RUNS`, `WARMUP`, `SKIP_LOAD`, `ANSWERS_ONLY`, `PORT_BASE`, `SERVER_MEM_MAX`, `CLIENT_CPU`) plus `JENA_HEAP`, `JENA_STACK` (record with server cap), `QLEVER_MEMORY` (default `8G`, distinct from `SERVER_MEM_MAX`), and `COLD_RUNS=3`. Standard suites default to ports from `28300` and long writes from `28400`, below the ephemeral range.

Fluree returns unquoted plain strings for TSV SELECT requests instead of [W3C-quoted TSV literals](https://www.w3.org/TR/sparql11-results-csv-tsv/#tsv-terms), while typed answer checks use JSON. Native endpoint timings therefore include this serialization difference and are not format-matched Fluree ratios. ASK queries use SPARQL JSON on every engine.

#### Timeouts

Each suite sets a default request limit `MAX_TIME`. Clients abort at `MAX_TIME`, and servers use `MAX_TIME + TIMEOUT_MARGIN` (15 s) to stop abandoned queries. Any failure reaching `MAX_TIME` records as `timeout`.

#### Probes and restarts

After startup, every selected query runs once untimed before Hyperfine warm-ups, and `scripts/bench-probe.sh` sends one untimed probe immediately before timing each query. A probe failure or timeout records a single `error` or `timeout` sample and skips Hyperfine so failing queries do not pay `MAX_TIME` 12 times.

After each failure and after each timed query, every server must answer a one-row health query within 30 s. Unresponsive servers restart and log to `results/restarts.json` (protecting against Fuseki 5.1 deadlocking TDB2's node-table cache after a `StackOverflowError` in `knows-reach`). WatDiv runs servers together, so a wedged server is marked `error` for remaining queries. Any server that died (for example from OOM) restarts before the next query; a server that cannot restart is skipped while the suite finishes other engines, writes the record, and exits `1`.

#### SP²Bench

SP²Bench v1.01 (BSD) is built from checksum-pinned release sources via `scripts/bench-sp2b/sp2b.nix` with a constant random seed and 17 queries. The script converts Turtle to N-Triples once with `sparkles tools convert` and sets a 600 s request timeout.

- **Response cap for `q4`:** the harness passes `--max-result-mb 4096` unless `SPARKLES_ARGS` sets a limit (production default is 1 GiB) because 10M `q4` produces 41,073,618 rows (1,955,839,207 bytes TSV).
- **Large TSV fingerprinting (`row-sha256-v1`):** `q4` and `q6` consume full TSV responses within the request deadline, then externally sort and hash normalized row digests offline under a 64 MiB sort budget (rejecting blank nodes, triple terms, and ordered queries). Legacy fingerprints and `row-sha256-v1` never vote together; recapture peers in a fresh directory when formats differ.
- **Source oracle and qualification:** correctness checks run one engine at a time, reviving stopped servers and recording bounded previews and structured failure classes. Afterward, [oracle.py](../scripts/bench-sp2b/oracle.py) verifies pinned `q4`, `q5a`, `q6`, `q8`, and `q12b` query bytes, reconstructs answers from N-Triples, and writes `answer-validation.json` and `sp2b-oracle.json` (algorithm mismatches get `algorithm-mismatch` verdicts without aborting peers). Records include full latency distributions and `settings.resourceLimits`. [qualify.py](../scripts/bench-sp2b/qualify.py) writes a separate derived record without modifying raw records or claiming majority agreement.

#### LUBM

Scale is the university count (100 universities $\approx$ 13.4M triples). UBA 1.7 and `univ-bench` carry no license text, so the script downloads and verifies them against `scripts/bench-lubm/pins.tsv` at run time; the 14 queries live in `scripts/bench-lubm/queries.txt`.

- **Materialization:** `sparkles graph reason run` materializes `rdfs` and `owl-rl` on separate copies (`--infer-profiles` / `INFER_PROFILES` selects a subset; `INFER_THREADS` sets `--threads`), recording wall time, peak RSS, derived count, estimated peak heap (`sparkles graph reason status`, or `null` on older builds), and sorted derived SHA-256 into `results/inference.json` (`DERIVED_DIGEST=0` skips the streaming `sort`, which spills roughly the derived N-Triples size into workdir). The `--profile` closure (default `owl-rl`) is dumped once and loaded by every engine; materialization tables go to `results/summary.md` (or `results/inference.md` when `ENGINES=""`).
- **Jena and peers:** `--jena-reasoners` (`JENA_REASONERS`) times Jena's `rdfs`, `owl-micro`, `owl-mini`, and `owl` in-memory models via `sparql` count (measuring base JVM+parse separately) under `JENA_REASON_TIMEOUT` (3600 s) and `JENA_HEAP` (8G). Jena closure counts are not comparable with Sparkles because Jena derives extra triples (`rdfs:Resource`, self `owl:sameAs`). Fluree runs over the materialized dump with query-time reasoning off; QLever and Oxigraph have no reasoner.

#### OWL2Bench

Scale is the university count (1 to 200; 1 university = 54,815 TBox + ABox triples). The Apache-2.0 generator and CC-BY-4.0 Zenodo queries are downloaded and verified against `scripts/bench-owl2bench/pins.tsv` at run time, running the 2020 jar with seed 1 on nixpkgs Java 8 (the July 2026 jar wrote its ABox in a mismatched namespace and is rejected). The suite uses the OWL 2 RL TBox and 18 RL queries (`queries/profiles.tsv` lists all 22), running materialization, Jena, and query comparisons as for LUBM with `owl-rl` default.

OWL 2 RL closure grows superlinearly: at 1 university, 1.31M of 1.40M derived triples come from symmetric transitive `hasSameHomeTownWith` cliques returned by `q20`. Larger scales run sequentially until hitting resource limits, recording failures as results.

#### BSBM

Scale is a product count or `1m` (2,785), `10m` (28,480), or `100m` (284,826) (~360 triples/product; other sizes use 2,848 products/million). Because BSBM tools are GPL-3.0, the script requires `SPARKLES_ALLOW_GPL_BENCHMARK=1`, downloads and checks pins in `scripts/bench-bsbm/pins.tsv`, and runs the forward-chaining generator and driver with fixed seeds.

- **Fixed-instance checks:** the harness captures 3 distinct instances per template against a local stub endpoint, compares answers before timing (excluding engine-defined DESCRIBE), and widens `ORDER BY` + `LIMIT`/`OFFSET` queries by one row on each side to exclude legal tie boundary differences. Timed instances pool into one template result.
- **Multi-client driver:** the driver runs 50 warm-up and 500 measured mixes at 1, 4, and 16 `--clients` under wall budget `BSBM_MAX_TIME` (1800 s, `BSBM_KILL_AFTER` 5 s). Per-query XML timeouts, logged errors, or non-finite metrics invalidate throughput (`timeout` or `error`), while logs capture completed mixes, latency percentiles, `failure_class`, and bounded excerpts. Across successful runs without timeouts, average query counts are compared only between runs with equal mix counts, excluding RDF/XML byte counts for DESCRIBE and CONSTRUCT. When multiple engines participate, each engine whose own runs agree casts one vote (engines whose runs disagree are excluded), whereas when only one engine participates, its individual runs vote directly. Averages within `0.05` or `1%` count as equal, and because that tolerance is not transitive, an ambiguous majority (two values tied for the most support with different supporters) leaves the query unjudged. Mismatches against a clear majority record `answer-disagreement`.
- **Connections and RDF/XML:** the driver sets `-Dhttp.keepAlive=false` because Java keep-alive triggers QLever delayed TCP ACKs (cutting 500-product smoke QMpH from 2,702 to 1,666). QLever 0.5.48 rejects `Accept: application/rdf+xml` on Explore `q9` (DESCRIBE) and `q12` (CONSTRUCT) with HTTP 406, so pre-mix probes record `unsupported-response-format` and skip the standard mix; `explore-mix-select` (`results/qmph-select.json`, using `ignoreQueries.txt` while keeping identical parameter draws) compares all five engines.
- **Business Intelligence (`--usecase bi`):** runs only the BI mix (no DESCRIBE/CONSTRUCT; Explore+Update is not run), retains raw JSON, and invokes `scripts/bench-bsbm/bi-answer-oracle.py DATASET.nt QUERIES RAW --json answer-validation.json` (plus standalone `bi-float-oracle.py` for q4/q5 inspection). The streaming oracle checks binary32 summation bounds for q4, q5, and q6 and legal cutoff ties for q7, writing version 1 SHA-256-bound receipts checked by the recorder and summary (`capture-error` marks invalid JSON without blocking peers).

### Long write runs

`scripts/bench-longwrite.sh` (`mise run bench:longwrite [data] [workdir]`) runs sustained concurrent reads and writes with online compaction against each engine in turn (default 1,000,000 people = 10.5M triples, or an N-Triples file or `.nt.zst` directory).

```sh
mise run bench:longwrite 20000 target/lw-smoke --engines sparkles --seconds 120   # smoke
mise run bench:longwrite                                    # 10.5M, five engines, 1 h each
mise run bench:longwrite 1000000 target/lw-4h --engines sparkles --seconds 14400   # 4 h
mise run bench:longwrite ~/.cache/sparkles-bench/billion/50m/data target/lw-dbpedia \
    --engines "sparkles qlever oxigraph"                    # DBpedia 50M slice
```

- **Pre-run answer gate:** every engine answers the reader queries on the loaded store; engines failing or disagreeing with a 3-engine majority are skipped as `error` or `answer-disagreement` unless `IGNORE_ANSWERS=1`. Each qualifying engine then runs alone on a fresh store copy under `scripts/bench-longwrite/longrun.py` for `--seconds` (default 1 h).
- **Load generator:** runs 16 reader processes (`--readers`, rotating `scripts/bench-longwrite/synthetic.txt` or `bench-billion/queries`) and 1 writer (`--writers`, inserting/deleting `<http://example.org/lw/w/n> ex:lwValue "n"` in batches of 1 or 100 with a 200,000-triple delete floor, optional `--write-rate`, 10 ms to 1 s error backoff, 100,000 uncertain-triple cap, new connection per request). On hosts with $\ge 4$ CPUs, clients pin to the last quarter (`CLIENT_CPUS`) inside a session capped at run time + 15 minutes.
- **Monitoring and durability verification:** a monitor polls RSS, block-device writes, whole-disk flushes (traced through `/sys/block` so LVM volumes report physical flushes), and Sparkles `/$/stats/bench` compaction stats every 5 s, plus `du` every 60 s (`--disk-every`), writing per-minute series to `results/longwrite.json` (summary medians start at minute 2). A 60 s idle `BASELINE` nets out background I/O per committed write to classify X06 §5.1 durability. Because multiple writers share a write under group commit, durability inference reads the device-write ratio from a single-writer run, and flushes alone do not decide the class (`O_DIRECT` + `O_DSYNC` in Sparkles produced 1.6 device writes and 0.03 flushes per single-writer commit in smoke testing).
- **Crash recovery and status:** after the run, the harness checks `lwValue` state via SPARQL JSON, kills the server with `SIGKILL`, restarts and re-checks (timing log replay), then performs a clean restart and third check. TDB2 is not compacted online (disk growth is reported); QLever keeps updates in memory (losing them on restart and growing RSS to 27 GiB in a 1-minute smoke run, so enforce `SERVER_MEM_MAX`). Server logs copy to `logs/`. An engine scores `error` when a state check fails or cannot decide, when no write succeeds, when more than 1% of reads or writes fail, when the server crashes, or when a `synced` or `written` engine loses acknowledged writes after `SIGKILL` or restart. Results go to `results/summary.md` and `results/record.json` (mode `longrun`, record version 2+).

### Result records and regressions

`scripts/bench-record.py` writes and validates common result records (`results/record.json`), and `scripts/bench-regressions.py compare` flags regressions across records. New records use version 3; versions 1 and 2 remain readable (`longrun` mode requires version 2 or higher), and unknown versions are refused.

- **Record entries:** each `(engine, query, mode, clients)` entry stores samples in milliseconds (or per-minute medians from minute 2 for `longrun`), median, p95, answer fingerprint and agreement flag, durability class for writes, and status (`ok`, `timeout`, `error`, `oom`, `answer-disagreement` for unresolved majority mismatch, or `wrong-answer` only for a failed independent oracle).
- **Manifests (`results/manifest.json`):** store harness commit, Sparkles binary checksum and optional `SPARKLES_COMMIT`, peer versions, checksums, licenses, and nixpkgs store paths, host hardware, kernel, filesystem, memory limit, client CPU, data checksums, and timestamps.
- **Builder options:** `bench-record.py build` also reads `bench.sh` output, `--pool-instances` pools template instances such as WatDiv's `L1-3`, `validate FILE` checks the schema, `--reuse ENGINE=MANIFEST` carries over peers on matching host, version, and checksum into `manifest.reused`, and `manifest --data-path PATH|LICENSE|PARAMS` handles paths containing `=`.

```sh
scripts/bench-record.py build --suite synthetic --scale 10.5m --results .artifacts/bench/results \
    --manifest .artifacts/bench/results/manifest.json --out .artifacts/synthetic-10.5m.json
scripts/bench-regressions.py compare .artifacts/bsbm-explore-base.json \
    .artifacts/bsbm-explore-tip.json
```

`compare` pairs results oldest-first by suite, scale, engine, query, mode, and clients. Sparkles regressions trigger when a median slows by >10% with non-overlapping sample ranges, slows by >5% across two consecutive comparisons, drops throughput (`qmph` or `qps`) past those thresholds, changes answer fingerprint, or leaves `ok` status (exiting `1`). Run `mise run test:bench-scripts` to test both tools.

### Rewrite gates

Five gates guard execution and storage changes. Each gate writes a versioned record via its `mise` task and compares it against a retained baseline under `docs/benchmarks`. Any change to an executor path, an incremental-view path, the reasoner query path, a vocabulary reader, or the WAL reader must run every gate it touches, compare each record against its baseline, and report the comparisons.

| Gate | Task | Host | Baseline |
|---|---|---|---|
| Eager-against-cursor matrix | `mise run bench:executors` | Reference Intel i5-13500, alone | [Synthetic results](benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) |
| W3C suites under streaming execution | `mise run test:w3c:streaming` | Any | [Engine results](benchmarks/engine/RESULTS.md#w3c-suites-under-streaming-execution) |
| Incremental view maintenance | `mise run bench:incr` | Reference Intel i5-13500, alone | [Writes results](benchmarks/writes/RESULTS.md#incremental-view-gate-baseline) |
| Derivation on demand and RDFS on read | `mise run bench:reasoning-latency` | Reference Intel i5-13500, alone | [Reasoning results](benchmarks/reasoning/RESULTS.md#query-time-reasoning-latency) |
| Instruction counts of vocabulary scans and WAL replay | `mise run bench:insn` | Dedicated Intel i5-13500 | [Engine results](benchmarks/engine/RESULTS.md#instruction-counts-of-vocabulary-scans-and-wal-replay) |

`scripts/bench-gate.py` writes and compares gate records containing host, build commit and hash, workload settings (including runtime `SPARKLES_` switches and input/generator digests), metrics (with multi-process medians and ranges), and fingerprinted checks.

```sh
scripts/bench-gate.py compare docs/benchmarks/synthetic/runs/2026-11-01-executor-matrix-forge-6cd4b67e/record.json \
    .artifacts/bench-executors/<time>/record.json
```

- **Environment matching:** `compare` refuses non-finite values, duplicate keys, or mismatched suite, scale, workload settings, host, ELF `.comment` compilers, metric units, or `scripts/bench-gate.py build-config` output (which captures release profiles, Cargo config, override env vars, and `scripts/mbx-policy-key.py` digest; `--allow-different` forces a diagnostic diff). The W3C gate is marked `host_independent` and is exempt from host, compiler, and build-config matching. Build candidates inside `nix develop` to match reference baselines, and pass `--build-config` for prebuilt matrix binaries. Because `build-config` does not capture `MBX_LEARNED_INCREMENTAL` reuse, timed binaries must disable it.
- **Thresholds and confirmation:** metrics orient so ratios above `1` are losses (`--threshold`, `--keys REGEX`, `--floor V` filter metrics without skipping checks). Missing metrics or checks, failed checks, changed fingerprints, or ratios greater than 1 and at or above 1 plus the threshold (`ratio > 1` and `ratio >= 1 + limit`, with non-overlapping process ranges when present, so unchanged metrics at a zero threshold pass) exit `1`. Thresholds are 5% for the matrix (0% allowance under 0.3 ms per X14), 10% for incremental views and reasoning latency, and 0% for instruction and W3C counts.
- **Cross-day confirmation:** timing flags against an older baseline must be confirmed with a same-host interleaved A/B (`scripts/screen-query-worker.sh` with `EXECUTION`, or `bench:remote --executor boat:bx_ID --execution` for a first screen); confirmed slowdowns require a roadmap follow-up. W3C counts and five-process instruction ranges stand without an A/B.

#### The eager-against-cursor matrix

`mise run bench:executors` builds the release server and runs `scripts/bench-executors.sh` across the 31 `bench.sh` queries in `execution=eager` and `execution=streaming` modes at 1.05M and 10.5M triples, with 12 and 1 Rayon threads. Each of the four cells invokes `scripts/screen-query-worker.sh` from a cleared environment (`PATH`, `HOME`, `TMPDIR`, `LANG`) for two A,B,B,A rounds (3 untimed + 10 timed requests per server), storing digests of the query files, `scripts/gen-data.py`, and uncompressed datasets.

- **CPU pinning and metrics:** 1-thread cells pin the server to CPU 2 and client to CPU 4 with idle spinners (leaving a ~2 ms wall-time floor, so `/exec` decides short queries). Multi-thread cells pin the server to CPUs `0..T-1` and client to CPU `T` without spinners (putting the server on all 6 P-cores + HT and the client on an E-core on Intel Core i5-13500). Records store both server `execMs` (`/exec`) and `curl` wall time (`/wall`, needed for large streamed answers such as `export-500k`).
- **Answer checks:** before timing, both modes must match on sorted TSV checksums (projected-variable order digests for `ORDER BY`, full row order for expression `ORDER BY`, and row count, distinct count, header, and input-triple membership for unordered `LIMIT` such as `export-500k`). Every timed `application/x-sparkles+json` response is also digested and checked across all processes and modes.
- **Running and scoring:** a two-arm run takes about 2.5 hours on the reference host and refuses to start alongside another compiler or server. The X14 gate allows no 12-thread query 5% or more slower; `--best-of eager,streaming` scores against the faster baseline mode, and `--modes` selects diagnostic modes.

```sh
flock ~/lanes/.bench.lock flock ~/lanes/.heavy.lock mise run bench:executors
scripts/bench-gate.py compare BASELINE .artifacts/bench-executors/<time>/record.json --keys '/exec$'
scripts/bench-gate.py compare BASELINE .artifacts/bench-executors/<time>/record.json --keys '/wall$' --floor 5
```

Passing `--base BASE_BINARY` runs a four-arm interleaved A/B of two binaries (`base-eager`, `tip-default`, `base-streaming`, `tip-streaming` and reversed, alternating starting binary across an even round count; `--base-modes` and `--modes` customize arms; each binary loads its own store). Both toolchains must match unless `--force` is set. Four-arm runs take roughly twice as long and decide only between the two builds on that host:

```sh
flock ~/lanes/.heavy.lock mise run bench:executors --base BASE_BIN --base-commit BASE_REV \
  --base-build-config "$BASE_CONFIG" --commit TIP_REV --build-config "$TIP_CONFIG" TIP_BIN
scripts/bench-gate.py compare .artifacts/bench-executors/<time>/record.json \
  --best-of base-eager,base-streaming --keys '/exec$'
```

For queries under 0.3 ms, run `scripts/x08-gates/prepare.sh WORK` followed by `scripts/x08-gates/latency.sh --base BASE_BIN --tip TIP_BIN --base-build-config "$BASE_CONFIG" --tip-build-config "$TIP_CONFIG" WORK` across `tip-second`, `tip-first`, and `same` runs (1 Rayon thread, 300 timed requests per query by default; `--base-execution`, `--tip-execution`, `--queries`, and diagnostic `--force` configure the run). The harness requires matching compilers and both build configurations unless `--force` is passed for a diagnostic run that decides nothing. It requires at least 10 A,B,B,A rounds (default 20), and by default loads separate stores per binary in `tip-second` and `tip-first`. X14 decisive runs keep store formats unchanged and require at least 12 A,B,B,A rounds, 200 to 300 timed requests per query, and `--share-store` so both binaries serve from one store across all three runs. `answers.py` verifies TSV and timed native digests, and `combine.py --labels base,tip` cancels position bias. A query passes when the 95% upper bound is at most `1.02` or median added time is at most `0.5 µs`.

#### W3C suites under streaming execution

`mise run test:w3c:streaming` runs the `streaming_` tests in `crates/sparkles-core/tests/w3c.rs` covering SPARQL 1.0, 1.1, and 1.2, Jena CDT and property functions, and (with `geo`) Oxigraph's GeoSPARQL tests through 4,096-row streaming cursors with eager fallback for non-streaming operators (`sparql_query_cursors_` tests 1-, 2-, and 3-row batches). Unlisted failures, added fallbacks, or fewer passes fail the gate; `mise run test` and CI run these tests as well.

#### Incremental view maintenance

`mise run bench:incr` runs all ignored tests in `crates/sparkles-incremental/tests/incr_bench.rs` in release mode with `INCR_BENCH_JSON` across 5 processes (`--processes`, `--people` default 200,000, `--threads` default 12). It times build, query, and pass costs for five views, write latency and catch-up with 0, 10, and 100 views, unsubscribed and live-query commit paths, inferred-data view rounds, and four property-path views (`paths/`, fingerprint `paths/workload`), checking view equality and catch-up outside timed intervals. A run takes about three minutes on the reference host.

#### Derivation on demand and RDFS on read

`mise run bench:reasoning-latency` runs `crates/sparkles-reasoner/examples/reasoning_latency.rs` on generated LUBM data (default 10 `--universities`, ~1.3M triples, 12 `--threads`) across all 14 `scripts/bench-lubm/queries.txt` queries with the result cache off. Over 5 rotated `--rounds` of 3 `--reps` each, it times materialized stores, `nocache` demand, cached demand (up to $2^{32}$ derived facts/query), and RDFS-on-read for the `rdfs` and `owl-rl` profiles, verifying stable answer hashes against materialization before and after every timed run.

#### Instruction counts of vocabulary scans and WAL replay

`mise run bench:insn` runs `crates/sparkles-core/tests/insn_screen.rs` on Linux (`kernel.perf_event_paranoid <= 2`), summing calling-thread user-space perf counters across hybrid Intel core types over 5 `--reps` in 5 `--processes` (~30 s on the reference host after build).

- **Measured cases:** front-coded and FSST vocabularies (20,000 `--items`: open, full scan, stride-7 decode, 50,000 random and checked-cursor ID lookups, present/missing key lookups, prefix ranges), store open with 0 versus 2,000 `--commits` WAL replay, and five `snapshot_at` historical reads (1/10 forward, 9/10 backward, memory-capped variants, and pinned post-compaction generation scan).
- **Guards and noise:** every result is checked against a full scan or quad digest, counters refuse multiplexing, and other process threads must use at most 20 ms CPU time. Intra-process counts repeat within ~0.1% (a few percent for tiny opens), while address placement can shift a few cases by up to 11% across processes, so the gate compares five-process ranges.

### Explicit remote executors

`mise run bench:remote --executor boat:bx_ID A B`, `bench:remote-writes`, and `bench:jena-remote` run on admitted warm Boat workers under the [remote executor contract](REMOTE-EXECUTORS.md), keeping lifecycle ownership separate from workloads and keeping both arms and reruns on one isolated worker. Always pass `--executor` (`bench:remote` and `bench:jena-remote` accept only admitted Boat workers; `bench:remote-writes` also accepts `--executor local`).

The batch query screen of record runs alone on a quiet dedicated Intel Core i5-13500 host under its locks. A Boat screen is approximate and decides nothing because same-binary process variance on a shared VM exceeds the screen's 3% bound.

### Timing runs on an Intel host

`scripts/timing-kit.py` stages, validates, and queues interleaved runs for `scripts/screen-query-worker.sh` on a dedicated Intel Core i5-13500 host.

- **Staging and preflight:** `stage` builds a run directory from one base binary and one or more tips sharing data, queries, and settings (running palindromic rounds; pairs sharing base processes are not independent). `preflight` checks explicit server/client CPUs, spin loops, at least two variant runs per round, at least three control queries $\ge 0.3$ ms, matching clients, and binary hashes; `--host-side` also checks online non-SMT P-cores, free ports, lock paths, and unset `MBX_REMOTE_URL`.
- **Launch and verdict:** `launch` verifies locally and remotely, copies the stage under locks, and queues a systemd user unit taking `~/lanes/.bench.lock` then `~/lanes/.heavy.lock` (`--dry-run` prints commands). `run` re-verifies under locks, times pass 1, reruns flagged queries with more rounds, and writes `verdict.md`. Any missing, failed, or differing answer across arms invalidates the pass.
- **Expected answer changes:** bug fixes that intentionally change query outputs pass `stage --expected-answer-change q1,q2 --expected-answer-change-reason "..."` (`EXPECTED_ANSWER_CHANGE`, `EXPECTED_ANSWER_CHANGE_REASON`). Those queries allow differences between binaries only. Each variant must still give one self-consistent answer, arms that run the same binary must still agree with each other, and any failed or missing check still stops the pass. Listed queries whose answers stay unchanged are reported without stopping the pass, and `preflight` rejects a list without a reason or any name not among the staged queries.
- **Shadow early stopping (`EARLY_STOP=shadow`):** replays stopping rules on finished passes (`timing-kit.py shadow PASS_DIR`) into `shadow.md` and `pass1/shadow-X-Y.json` without changing verdicts or reruns. `EARLY_STOP_RULES=bound` (default) stops a non-control query once both `/exec` and `/wall` meet the stopping rule after at least three rounds. A metric stops as clearing the bound when its 99.5% t-interval lies wholly below the bound and its pooled ratio is also below the bound, or stops as flagging when the interval lies at or above the bound. `every-round` stops at the first round at or below `1` and flags only when all scheduled `ROUNDS` or `RERUN_ROUNDS` exceed `1` with more than 0.5 µs median added time (missing scheduled rounds mark the metric undecidable). `bound,every-round` takes the later stop. Controls always run all rounds and trigger fallback when same-binary spread sits between 2.2% and 3%.
- **Experimental clients and spin loops:** `REQUEST_CLIENT=persistent` (with optional `REQUEST_GAP_MS` and `stage --clients`) replaces per-request `curl`/`grep`/`awk` forks with one kept-alive process; it remains uncalibrated until Intel runs confirm matching verdicts. `SPIN_LOOP=syscall` (`stage --spin-loop syscall`, redirecting to `/dev/null`) avoids 1 ms scheduler-tick wake delays seen with `SPIN_LOOP=user` under `Dynamic Preempt: lazy` 1000 Hz kernels; `SPIN_LOOP=user` stays default until qualified, and runs using different loops never compare (`env.txt` and `verdict.md` record the loop).

### Query screens

`mise run bench:remote` runs `scripts/bench-remote.sh` to compare two revisions or binary paths (`A` and `B`) on an admitted Boat worker across all `bench.sh` queries except `export-500k` using `scripts/gen-data.py` data cached as zstd.

```sh
worker=boat:bx_ID   # an admitted warm Boat worker
mise run bench:remote --executor "$worker" --build-host "$worker" main my-branch      # 1.05M triples, every query
mise run bench:remote --executor "$worker" --build-host "$worker" <base-rev> <tip-rev> --queries "optional-count minus regex-iri"
scripts/bench-remote.sh --executor "$worker" --build-host "$worker" --people 1000000 --rounds 4 main my-branch   # 10.5M triples
```

- **Build cache and keys:** revisions build from `git archive` (inside `nix develop` locally, or via `scripts/build-host.sh` remotely) into `~/.cache/sparkles-screen` (`SPARKLES_SCREEN_CACHE`) using Boxington's shared cache, per-archive managed targets with leases, and per-entry `flock` locks. Source trees under `~/.cache/sparkles-screen/src` are cleaned after each run, and stale trees from killed runs are removed on the next build of that entry. Cache keys combine the commit and the SHA-256 of `--cargo-args` (only feature flags and `--locked`, `--offline`, or `--frozen` are accepted). Entries reuse only when `build.txt` matches the cargo arguments, and compiler changes require removing the cached entry by hand.
- **Build host selection:** `--build-host` selects `local`, a named host, or `auto`. `auto` picks the first reachable host in `SPARKLES_SCREEN_BUILD_HOSTS` (or `~/.config/sparkles/screen-build.env` via `SPARKLES_SCREEN_BUILD_CONFIG`) with a free `~/lanes/.heavy.lock`, no running gate unit, and at least 20 GiB free (`SPARKLES_SCREEN_BUILD_MIN_FREE_GB`). The benchmark host is skipped by `auto` and refused if named.
- **Remote build limits:** remote builds transfer a zstd archive to `~/lanes/screen-build` and run `scripts/screen-build.sh` inside `screen-build-<commit>-<suffix>` with release `debug = 1` intact for cache hits and matching `mbx` version. On swapless Boat workers, the default 12 GiB cap can OOM the ~12+ GiB server link, so dedicated screen workers admit `SPARKLES_BOAT_BUILD_MEMORY_MAX=13G` (range 8G to 13G) and `SPARKLES_BOAT_BUILD_JOBS` (default 6, range 2 to 8). When `--build-host` matches `--executor`, binaries stay on the worker ([Remote executors](REMOTE-EXECUTORS.md)).
- **Worker execution and reruns:** `scripts/screen-query-worker.sh` (requiring only `bash`, `busybox`, `curl`, and `zstd`) loads separate stores and checks sorted TSV answers. It runs 4 `--rounds` of A,B,B,A on CPU 2 (`RAYON_NUM_THREADS=1`) and CPU 4 (client) with idle spinners (`--no-spin` disables), 3 `--warmup`, and 20 `--reps`. Results land in `.artifacts/screen-query/<time>` (`--out`) with `summary.md`, `manifest.txt`, and `results/samples.tsv`. Any query with execution ratio at or above `1.10` (`--flag-ratio`) reruns on fresh stores for 8 `--rerun-rounds` of 40 `--rerun-reps` into `rerun/` (`--no-rerun` skips).
- **Compiler checks and VM limits:** `.comment` checks reject mismatched toolchains (such as GCC 16.2 and Clang 21 against shell GCC 15.3 and Clang 22, which differs by 11 to 33 thousand instructions per request) unless `--allow-mixed-compilers` is passed. Because Boat workers are shared VMs, screens resolve only changes of roughly 10% or more, and queries under 0.1 ms remain noisy.

### Write screens

`mise run bench:remote-writes` runs `scripts/writes-remote.sh` on local Linux or an admitted Boat worker (`scripts/screen-write-worker.sh`, summarized by `scripts/screen-write-summary.py`) into a fresh `.artifacts/screen-write/<time>.<suffix>` directory (`--out` refuses existing paths or symlinks).

- **Build cache and provenance:** revision builds cache in `SPARKLES_SCREEN_CACHE/writes-v2` keyed by commit and exact `--cargo-args`, writing `bin-<id>.build.json` provenance receipts (`--build-host` uses `scripts/screen-build.sh` as in query screens). Because the cache does not isolate external compiler or environment changes, switch cache roots after toolchain updates; missing or inconsistent receipts refuse reuse.
- **Indexes, views, and delay:** `--index text|geo|embed` builds a secondary index after loading (`embed` adds `--no-embedding`), and `metrics-<run>.txt` records peak RSS. `--views async:N`, `graph:N`, and `commit:count` register table, graph, or in-commit grouped `COUNT` views via `sparkles graph view put` before server startup to measure F13 commit overhead. `delay-us=4000` injects 4 ms per sync/write-through write on fast drives; calibrate on the test host and measure reader tails on the reference Intel host.
- **Client driver (`scripts/write-bench.rs`):** sends updates on kept-alive connections, requires contiguous distinct receipts, retries only pre-send write or idle-close failures (unreadable responses fail the run), and paces `writers` and `mixed` scenarios with `--write-rate N` (variant names must be shell identifiers).

### Other scripts

* `scripts/gen-data.py N` generates a synthetic dataset for benchmarking.
* `scripts/gen-geo.py N` generates a GeoSPARQL dataset (points around cities, lines, polygons, and an administrative hierarchy) and its queries.
* `mise run bench:jsonld [NODES] [ROUNDS]` times JSON-LD algorithms on a synthetic document without a database or network.
* `scripts/bench-geo.sh N` times GeoSPARQL queries with and without the spatial index (and kNN without spatial rewrites) after checking answer parity.
* `scripts/geosparql-benchmark.sh` runs the GPL-2.0 GeoSPARQL Compliance Benchmark from a pinned checkout in `target/` only when `SPARKLES_ALLOW_GPL_BENCHMARK=1` is set.
* `scripts/backup-bench.sh DB` (`mise run bench:backup DB`) times full backup, incremental backup after small commits, restore, and verification against an `fs` repository.

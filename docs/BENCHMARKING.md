# Running benchmarks

This guide explains how to measure Sparkles: which host to use, how comparison engines are
pinned, how release builds are configured, and what each benchmark harness runs and
writes. [BENCHMARKS.md](BENCHMARKS.md) summarizes the published results, the
[benchmark index](benchmarks/README.md) organizes every workload's methodology and result
pages, [PERFORMANCE-EXPERIMENTS.md](PERFORMANCE-EXPERIMENTS.md) records optimizations that
were measured and not kept, and [DEVELOPMENT.md](DEVELOPMENT.md) covers building and
testing.

* [Choosing a host](#choosing-a-host)
  * [Instruction counts before timing](#instruction-counts-before-timing)
* [Pinned comparison engines](#pinned-comparison-engines)
* [Release build settings](#release-build-settings)
* [Benchmark scripts](#benchmark-scripts)
* [Publishing and verifying records](#publishing-and-verifying-records)

## Publishing and verifying records

Imported result reports remain manually maintained, while the synthetic suite also keeps
[generated record tables and charts](benchmarks/synthetic/RECORDS.md) rendered from
explicit source selections. Run `python3 scripts/bench-docs.py --check` to verify every
retained source hash and confirm that generated output matches its selected records. Run
it without `--check` to rewrite only the generated report and charts; both modes refuse a
modified raw record.

To publish a new run, store its original JSON and manifest under the workload's
`runs/<run-id>/` directory (using the SHA-256 of the raw bytes as the run ID), register
its content hash and context in `RUNS.json`, and select it in `report.json`. Review the
host, source revisions, timing, durability and answer contract before selecting another
run. The renderer supports only single-client warm query records and does not convert
other assessment formats.

## Choosing a host

Each kind of claim needs a host that can resolve it.

Use available local resources for builds and validation first, with Boat for overflow
and isolation, as described under [remote executors](DEVELOPMENT.md#remote-executors).
Keep benchmark workers free for measurements. The batch query screen runs on a quiet
Intel host, and a Boat worker gives quick approximate checks that decide nothing. Keep
each A/B comparison on one host with matching tools and configuration,
retain the actual host identity with its results, and never compare timings from
different providers.

| Host | Use | Why |
|---|---|---|
| Boat worker, `mise run bench:remote --executor boat:bx_ID A B` | Use this worker for quick approximate A/B checks of changes of about 10% or more. | A Boat worker is a shared virtual machine. The same binary's speed moves too much between its server processes for a verdict. |
| `atlas` or `forge`, Intel Core i5-13500 | Use these hosts for the batch query screen, effects under about 5%, queries under 0.3 ms and changes sensitive to code generation. | The published numbers come from this microarchitecture, and a result that depends on how one CPU schedules a loop has to be measured on that CPU. |
| `forge` | Use this host for published reference numbers. | The main comparison tables use this host and preserve each run's environment. |
| `wally`, Intel Core i7-12800H with 32 GiB RAM | Use this host for separately qualified recovery of memory-heavy queries. | Run each engine alone, record power state and leave room for the OS. Keep these results separate from Forge and do not compute cross-host latency ratios. |

The microarchitecture matters. A fix to the merge join's zipper made `optional-count`
28.5% faster and `minus` 31.9% faster at 1.05M triples on atlas, and the same comparison
measured −1.0% and −1.8% on Namespace. The regression it fixed measured +15% on atlas and
+1.0% on Namespace.

A benchmark on `forge` or `atlas` runs alone. Move builds and other benchmarks off the
host first, run `fstrim` before a batch that loads or writes, and stop each server by its
PID or port before starting the next, because the engines are timed one request at a time
and an untrimmed SSD stalls writes and slows cold reads.

Build both sides of an A/B with the same compilers. The C compiler builds mimalloc, so two
binaries built with different C compilers differ on every request. A binary built outside
the Nix development shell with GCC 16.2 and Clang 21 ran 11 to 33 thousand fewer
instructions per request than the same source built in the shell, enough to make small
queries look slower on the other side. Build both revisions in `nix develop`.
`scripts/nsc-bench.sh` reads the compilers from each binary's `.comment` section and
refuses a pair whose compilers differ, and `readelf -p .comment` shows them for any other
comparison.

Build timed binaries with `MBX_LEARNED_INCREMENTAL=false`. Boxington's learned incremental
reuse once compiled one side of an A/B pair with a `.text` section about 2% smaller, and
that binary ran up to 12% to 19% slower on the same source. `scripts/nsc-build.sh` sets it
for every binary the query screen builds.

Unrelated source changes can still move linked query code. Compare both variant
orders, include a same-binary control, and count user instructions and cycles
before attributing a timing change to added execution work. The
[classification-batch diagnostic](benchmarks/synthetic/RESULTS.md#query-layout-after-the-classification-batch)
retains the plans, answers, counters and selected disassemblies for such a case.

Server ports belong below the kernel's range of ephemeral client ports, which is 32768 to
60999 by default (`/proc/sys/net/ipv4/ip_local_port_range`). A client connection that
happened to use a server's port as its own local port stays in TIME-WAIT for 60 s after it
closes, and until then the server cannot bind that port, even with `SO_REUSEADDR`. The
scripts warn about a port base inside the range.

### Instruction counts before timing

A change to query code is first screened by counting instructions per request on a
build host, and Intel timing is booked only when the counts or the kind of change call
for it. `mise run bench:request-insn BASE_BIN TIP_BIN` runs `scripts/request-insn.py`, which
serves both builds from one store in fresh processes, in rounds of A,B,B,A, with the server
on one performance core, the client on another, one Rayon thread and idle-priority
spinners on both cores. Performance counters opened on the server process before it starts
cover every thread it starts. For each query and execution mode the script reports the
user-space instructions per request of each build, the median over rounds of the per-round
ratio of their medians with a 95% bootstrap interval, the spread of each build's counts
over its processes, the ratio of CPU time and the context switches per request. It checks
each build's answers, refuses windows whose counters were multiplexed or missed a thread,
and counts an idle window of each process to show that the server's background work does
not reach the per-request counts.

The counts have a noise floor, which A-against-A runs measure on each host that screens.
On `stanley`, an Intel Core Ultra X7 358H, two such runs of eight rounds of 50 requests on
the 1.05M-triple store, one of a single binary and one of one source built on `wally` and
on `stanley`, gave intervals within 0.49% of 1 for queries under 2 million instructions
per request, except one at 1.07%, and within 0.17% for larger queries, most within 0.04%.
The small queries' counts spread by up to 4.1% over processes. A query is therefore
flagged when its interval does not lie within 1 ± 1% below 2 million instructions per
request, or within 1 ± 0.25% at or above it, and a lone flag of a small query near the
threshold is rerun with more rounds. On `wally`, two A-against-A runs of the screen's
queries on the same store, one of four rounds and one of eight rounds of 50 requests under
eager and streaming execution, each of a different binary, gave intervals within 1.6% of 1
for queries under 2 million instructions per request and within 0.32% for larger queries.
A count on `wally` therefore flags a query outside 1 ± 2% below 2 million instructions per
request, or outside 1 ± 0.4% at or above it. Under automatic execution a query can run on a different executor in different
processes, so its counts split into two groups. `str-filter-two` ran 225 or 272 million
instructions per request in different processes of one binary, and other automatic
queries spread by 20% to 90%. A flag on such a query is rerun under explicit modes before
it counts.

Counts are a one-sided screen. A flag sends the change to timing, and counts never size an
effect. Item 678's slower string floors added 13% to the instructions of `str-pair-lt` and
29% to `str-pair-names` against 25% and 33% in time on `atlas`, and under streaming the
counts flagged both and no other query. Item 1039's charged scan added 9.8% to the
execution time of a root scan and 8.8% to an export of 500,000 rows on `atlas`, and the
counts of every query stayed within the noise floor, those of the two scans within 0.04%.
Cycle profiles of its remaining cost on `root-limit` place about 1,300 cycles per block
in the new build's shared-batch construction, weak block handle and scan checks, which
retire a few hundred instructions, as the
[results](benchmarks/engine/RESULTS.md#per-request-instruction-counts) show. The counts
cover user space only, since `kernel.perf_event_paranoid` is 2 on the build hosts, so a
change in system calls, futex waits or page faults does not show either.

Counts also measure the whole request, and the response usually costs far more than the
execution that the [Intel rule](specs/X14-unified-executor/PLAN.md#the-intel-rule)
gates. The noise floor times the request's CPU time is the smallest change in
instructions, expressed as time, that the counts can see. A query whose gate is smaller
than that resolution cannot be cleared by counts at all. On `stanley` the resolution is
1.4 to 5.4 µs for every query of the matrix under 0.3 ms, against the Intel rule's 0.5 µs,
including a LIMIT of 1,000 rows over one scan at 2.2 µs under streaming. It is 135 µs for
the root scan and 1 ms for the export of 500,000 rows, whose execution takes 0.1 ms and
0.6 ms, and 59 µs for `optional-chain` under streaming against 2% of its execution, 48 µs.
The other 49 of the 76 query and mode cells resolve within 2% of their execution time.
A resolution within the gate is necessary for counts to clear a query, and it is not
sufficient, since instructions do not bound cycles. A few dependent divisions or a new
cache miss can add more than 2% to a query's time while adding almost no instructions.

Counts are enough to skip Intel timing when the change only adds or removes computation
on data the query already reads, reaches no query under 0.3 ms, stays within the floor on
every query and mode it can reach, and every such query resolves within 2% of its
execution time. A cost that such a change carries in cycles alone then reaches the batch
screen, which catches 10%, and the checks on `forge` after the push, which catch smaller
costs. Intel timing is required in every other case, which includes

* any count flag, and a split query that a rerun under explicit modes still flags,
* any reachable query under 0.3 ms, or one that does not resolve within its gate,
* changes to memory charging and budgets, allocation, atomic reference counts, locks,
  channels and the hand-off of work between threads, system calls and the response path,
* changes to memory or cache layout, the data a query touches, code generation or
  concurrency.

The script exits with 0 when every query is within the floor, 2 when a query is flagged or
split, and 1 when the run cannot clear anything, because a query lacks three rounds that
hold both builds, a window was not fully counted or the answers differ. It copies both
builds into the run directory before it starts, so a rebuild cannot change them between
epochs. The [runs behind these numbers](benchmarks/engine/RESULTS.md#per-request-instruction-counts)
keep every count, the builds' hashes and the queries.

Both builds come from one host with the same compilers, as for timing, although the
builds of one source on `wally` and on `stanley` counted the same within the floor.

## Pinned comparison engines

The flake exposes `apache-jena`, `apache-jena-fuseki`, `qlever`, `oxigraph` and
`fluree`, plus `benchmark-engines` with all their executables. Build them before a
benchmark so a cache miss or a compiler failure cannot interrupt a timed run.

```sh
nix build .#benchmark-engines
nix build .#qlever .#fluree
```

The Nix workflow builds these packages, the WatDiv and SP2Bench generators
(`watdiv-gen` and `sp2b-gen`) and the nixpkgs tools that the runners use, which
`nix/benchmark-tools.nix` lists, and pushes them to the binary cache at
`https://cache.kclj.io`. A host that trusts the cache downloads them instead of building
them. The flake's `nixConfig` names the cache, which Nix uses after asking or with
`accept-flake-config = true`. Hosts that run benchmarks unattended should list it in their
own `nix.conf` as an extra substituter with the key
`cache.kclj.io-1:StGAmbogIZLS5IAQD2IQCbbmIjv3Sq8rl/AVEw4Sy7s=`. The cache holds
Fluree's release binaries unmodified as well. A test in `scripts/bench-tests` fails when a
runner resolves a package that is not in the cached set.

Jena, Fuseki, QLever and Oxigraph reuse the definitions from the nixpkgs revision in
`flake.lock`. The current versions are Jena 6.2.0, Fuseki 5.1.0, QLever 0.5.48 and
Oxigraph 0.5.11. Fluree 4.2.2 uses the published release archives with SHA-256 hashes
recorded in `nix/fluree.nix`. Its Linux executable is patched to use the locked runtime
libraries. No Fluree source is read or built. The flake permits its Business Source
License package explicitly. Fluree is available on Linux x86-64, Linux ARM64 and macOS
ARM64. That release has no macOS x86-64 archive. The combined package includes Fluree only
on its three supported systems.

The HTTP comparison scripts resolve engines through these flake outputs, even when
another version is on `PATH`, and never through the host's nixpkgs registry, whose
compilers may not build the pinned QLever. Each package gets a GC root in the run's
`gcroots/` directory. `TDBLOADER`, `FUSEKI`, `QINDEX`, `QSERVER`, `OXIGRAPH` and `FLUREE`
can explicitly select other executables. The billion-triple loader also accepts `XLOADER`.
`FLUREE_VERSION`, when supplied without `FLUREE`, must match the packaged version.
Jena loaders and servers clear `JAVA_HOME` so their wrappers use the packaged JDK.
The RDFS oracle also defaults to the locked JDK, with `JAVA` as an explicit override.
The hyperfine timer is the `hyperfine` on `PATH`, which the mise pin supplies as hyperfine
2.0.0. The locked nixpkgs packages an older hyperfine, so the runners do not fall back to
it, and the Nix development shell does not provide one. A runner that times requests stops
when `PATH` has no hyperfine, and otherwise resolves the timer once and uses it for the
whole run. `HYPERFINE` can select another executable by its absolute path, under
any file name. Runs that time nothing, such as the long-write runner and the load step of
the billion-triple runner, do not resolve it. The geospatial, vector and SHACL write
runners call the `hyperfine` on `PATH` directly. The run manifest records the timer's
version in `hyperfine`. Other auxiliary tools prefer `PATH` and otherwise use the
repository's locked nixpkgs.

Every runner passes `--shell=sh` to hyperfine, except the vector runner, which passes
`-N`. Hyperfine 1 runs a command through `sh` by default. Hyperfine 2 runs it without a
shell by default and refuses a command with shell syntax unless the shell is chosen
explicitly. With `--shell=sh`, both versions run each command through `sh` and subtract the
measured start-up time of the shell from every sample, so their timings are comparable.

The runners and the record builder read the JSON export of both hyperfine 1 and hyperfine 2
through `scripts/bench_hyperfine.py`, and refuse an unknown `schema_version`. The module
turns either format into the fields of hyperfine 1, such as `times`, `exit_codes`, `mean`
and `median`. A result's name is its `--command-name`, which hyperfine 2 writes as `name`
and hyperfine 1 as `command`. The results files that the runners merge, such as
`<query>.json`, are always written in the hyperfine 1 layout. A rerun into an older results
directory therefore never mixes the two formats in one file. A result converted from
hyperfine 2 keeps the timer's version in `hyperfine_version`. The raw run records under
`docs/benchmarks` stay in the format that wrote them.

The locked nixpkgs builds QLever with GCC 15.3. GCC 16 rejects range-v3's late
`enable_borrowed_range` specialization for `std::string_view`.
[Upstream nixpkgs](https://github.com/NixOS/nixpkgs/blob/nixos-unstable/pkgs/by-name/ql/qlever/package.nix)
packages QLever 0.6.0 with a
[range-v3 patch](https://github.com/NixOS/nixpkgs/blob/nixos-unstable/pkgs/by-name/ql/qlever/fix-range-v3-borrowed-range-instantiation.patch)
that moves the specialization before its first possible instantiation, and disables
`-Wmaybe-uninitialized` to avoid a separate GCC 16 internal compiler error. A lock update
should keep those fixes and rebuild QLever before results are refreshed.

The binding comparisons keep their language-specific versions. Python's pyoxigraph
and rdflib dependencies are pinned with hashes in
`scripts/bench-bindings/python/requirements.txt`. Oxigraph JS, N3.js and Comunica use
`scripts/bench-bindings/node/package-lock.json` with integrity hashes and `npm ci`.
The JVM comparisons use the Jena version in `jvm/gradle/libs.versions.toml` and Gradle's
dependency locks and verification metadata. These are separate from the HTTP engine
packages because they measure libraries through each language's API.

The JVM driver's `sparql-initial-binding` case requires Jena 5. It calls the legacy
builder method through cached reflection so the driver also compiles with Jena 6,
which removed that API. Timings include the reflective invocation. Asking for this
case with Jena 6 fails before loading the dataset.

## Release build settings

Release builds compile `sparkles-core` and `sparkles-owl` as one codegen unit each and
every other crate with four. With four units for the engine crate, the split of its functions across units moved
with unrelated changes elsewhere in the crate, and so did the inlining of hot query loops.
A change that touched only SERVICE code once added 4.5% to the instructions per request of
`expr-order-key`. One unit gives `expr-order-key` 6.4% fewer instructions per request on
atlas, and in 24 interleaved rounds on forge it ran 5.3% faster, 12.72 ms against
13.43 ms, with no overlap between the ranges of round medians. `exists-join`, `star-join`
and `employee-docs` moved by 2% or less.

`order-by-full` is the one query that one unit makes slower. It runs the same number of
instructions under both settings, 26.67 billion per request at 10.5M, so it does no extra
work and no call in its sort lost its inlining. In 12 interleaved rounds on forge its
server time was 0.8% longer with one unit, 679.6 ms against 674.1 ms, slower in every
round, and its client time was the same, 1250.4 ms against 1250.5 ms. The difference
comes from where the sort's code lands, and it is small next to the gain on
`expr-order-key`, so the setting stays.

Generic code is compiled in the crate that instantiates it, so a function of the engine
that takes a writer or another type of the server is compiled with the server, in four
units, and its code placement moves with changes to the server. Such placement made
`optional-chain` at 10.5M take 6% to 13% more client time on forge in builds that ran the
same instructions within 1.7%. The eager result serializers therefore write into a buffer
whose type is the engine's, so they are compiled with the engine and pass 8 KiB pieces to
the server's writer. The cursor writers of streamed answers write into the same buffer.

A Namespace screen could not decide this setting. Its geometric mean was 0.997 for server
time, with queries under 2 ms moving 9% to 32% in both directions, so the pinned check on
forge decided it. A release rebuild after a change to `sparkles-core` takes about 35
seconds longer, 2m37s instead of 2m02s on atlas with six jobs.

`sparkles-owl` has one unit for the same reason. With four, the time of the classifier's
index stage moved by up to 7% with changes elsewhere in the crate that EL runs never
reach. One unit, with a saturation worker for each rule set, classifies `ore_ont_3836`
2.8% faster and `ore_ont_13482` 3.8% faster on one thread on forge, ChEBI lite 1.9% and
GO within 1%, and runs 3.8% fewer instructions on `ore_ont_3836`. The crate compiles in
25 to 27 s instead of 9 to 12 s on atlas. A release build of `sparkles-server` after a
change to the crate took the same time, 713.5 s against 711.7 s, since its dependents start
from its metadata, while a build of the `el_classify` example takes about 46 s instead of
21 s. The [EL classification results](benchmarks/el-classification/RESULTS.md#code-layout)
have the measurements.

## Benchmark scripts

### Engine comparison

`scripts/bench.sh` (`mise run bench [people] [workdir]`) compares Sparkles, Jena
(Fuseki), QLever, Fluree and Oxigraph over HTTP. The mise task's `--mode` flag chooses
what it measures. The script itself takes the size and the work directory as positional
arguments and reads the mode from the `MODE` variable, as in
`MODE=updates scripts/bench.sh 100000 .artifacts/bench`.

```sh
mise run bench 100000 .artifacts/bench                   # load, queries and memory
mise run bench 100000 .artifacts/bench --mode updates    # the queries after 5,000 commits
mise run bench 100000 .artifacts/bench --mode mixed      # readers and a writer at once
mise run bench 100000 .artifacts/bench --mode cold       # a restart with a cold page cache per query
```

The default mode loads every engine, checks the answers and times each query, a
single-triple update and the throughput of 16 concurrent clients. After the loads it
starts one engine's server at a time, with no other server running, checks that
engine's answers, times it and stops it. The fingerprints of all engines go to one
`answers.json`, which the summary and the record compare. Each load runs under GNU
`time`, which records its peak RSS, and the index size is the disk space the store takes.
The harness reads each server's RSS 2 seconds after it starts, after every query has run
once, and after the run. It also records the peak RSS during the throughput run. While it
checks the answers, it resets each server's peak RSS before every query (through
`/proc/<pid>/clear_refs`) and records how far the peak rose. For Sparkles it also reads
the size of the decoded-block cache from `/$/stats`, so the summary can show the RSS
without it. These readings go to `results/mem.json` and the memory tables of
`results/summary.md`.

The `updates` mode measures a store that has taken writes. It copies every engine's
store into `scratch/` in the workdir and serves the copies. Then it sends each engine
the same 5,000 commits (`--churn`), one request each. About 70% insert new
`foaf:knows` edges, types and tags, and the rest delete existing `foaf:knows`,
`foaf:name` and `rdf:type` triples. `scripts/bench-writes.py` generates these commits
once per workdir from `data.nt` with a fixed seed, so every engine gets the same input
and the answers stay comparable. The commit rate and latency go to `churn.json`. The
queries, the answer check and the memory readings then run on the changed stores, and
all results go to `results-updates/`. The churn and the suite run in one server process
per engine, because QLever keeps updates in memory and would lose them in a restart. The
harness never compacts the Sparkles copy, and 5,000 single-triple commits stay below the
10,000-quad minimum of automatic compaction, so its queries read the base index merged
with the delta of the commits.

The `mixed` mode runs each engine alone on a fresh copy of its store. For 30 seconds
(`--mixed-seconds`), 16 clients run `star-join` through `oha` while one writer commits
single-triple inserts as fast as the engine answers, or at `--write-rate` commits per
second. It reports the reads and writes per second and their latency percentiles.
Every request opens a new connection, as the curl requests of the other measurements
do, because on a reused connection QLever's answers wait about 40 ms for a delayed TCP
acknowledgement.

The `cold` mode stops each engine before every query and evicts its files from the
page cache. Then it starts the engine, records the time until it answers, and times one
query. It repeats this 3 times (`--cold-runs`) and keeps the median. The eviction asks
the kernel to drop every file of the store from the page cache (`posix_fadvise` with
`POSIX_FADV_DONTNEED`) from one process, which takes about a tenth of a second even for a
Fluree store of ten thousand files. It does not drop pages that are not yet written back.

The copies of the `updates` and `mixed` modes are removed at the end of the run unless
`KEEP_SCRATCH=1` is set. The servers listen on five ports from `--port-base` (default
3931), so runs with different bases can share a machine. Before a server starts, the
harness waits up to 75 s (`PORT_WAIT`) until its port can be bound, and refuses a port
that another process listens on. Results merge per engine, so `--engines qlever` measures
QLever again and keeps the other engines' numbers.

On a machine with less memory than the engines can use, set `SERVER_MEM_MAX` (for
example `SERVER_MEM_MAX=12G`). Each server then runs in a systemd scope with that memory
limit and no swap. An engine that exceeds it is killed on its own, and its remaining
queries are reported as errors. Without the limit, an engine that grows past the
machine's memory can make the whole machine stop responding.

### Full-text search

`scripts/bench-text.sh` (`mise run bench:text [people] [workdir]`) compares full-text
search on the same generated data. Sparkles and Jena Fuseki both answer `text:query`.
Fuseki serves a TDB2 store wrapped in a jena-text dataset with a Lucene index, and QLever
answers `ql:contains-word` over a text index built from its literals. Fluree is left out
because its documentation offers full-text scoring only in JSON-LD queries, and
Oxigraph has no text search.

The script loads each store without timing it, then times each text index build and
records the index size on disk. Sparkles and Jena index `foaf:name`, `ex:title` and
`rdfs:label`. QLever indexes every literal, since its text index cannot be limited to
predicates, so its queries join the matching literal with the predicate. There are seven
queries:

1. the top 10 by score for a rare word;
2. the top 10 by score for a common word;
3. a count of all hits of the common word;
4. those hits joined with a structural pattern;
5. two words that must both occur;
6. the hits of the common word with highlighted literals, which QLever cannot produce, so
   its form returns plain literals and only the counts are compared;
7. a stemmed search in English titles, which QLever runs for the indexed word, since it
   does not stem.

Before timing, the script compares every engine's hit counts and hit sets with
`scripts/bench-answers.py`. Scores and their order are never compared, because the
engines rank differently. QLever builds its index with explicit scoring, because its BM25
and TF-IDF scoring fail on language-tagged literals in version 0.5.48.

The query words are ones that the Lucene standard analyzer, the Tantivy tokenizer in
Sparkles and QLever split and lowercase the same way. A prefix query is left out because
QLever returns a row for each matching word, so a name with two matching words counts
twice. Sparkles and Jena both take `al*`. The script writes `results/text-summary.md` in
the work directory. `DATA` reuses a dataset that `scripts/bench.sh` generated. `PORT_BASE`
moves the three servers to the ports after it, and its default is 3940.

### DBpedia

`scripts/bench-billion.sh` (`mise run bench:billion [scale]`) runs a comparison on real
data, English DBpedia release 2022.12.01. It takes every English file of the generic,
mappings and text groups and the DBpedia ontology, 1.24 billion triples in all. The files,
their URLs and checksums are in `scripts/bench-billion/dbpedia-2022.12.tsv`. The scale is a
parameter, so routine runs stay small and the full dataset is one command away.

```sh
mise run bench:billion            # about 50M triples, Sparkles and QLever
mise run bench:billion 10m --no-cold --runs 3
mise run bench:billion 250m --engines "sparkles qlever oxigraph"
mise run bench:billion full       # every file: 1.24B triples
```

The first run downloads 12.7 GB, resumable and checksum-verified, into
`.artifacts/bench-billion` (`--workdir`) and recompresses it as N-Triples with zstd, which
takes 16 GB more and keeps no uncompressed copies. The release's `.ttl` files are
N-Triples except for 96,021 lines of `images` with a `\n` escape in an IRI, which no
N-Triples parser takes. They are dropped, so every engine loads the same triples. Some
IRIs hold U+FFFD and are not valid RFC 3987 IRIs. QLever, Jena and lenient Oxigraph keep
them, and Sparkles loads them with `sparkles load --lenient`.

A scale below `full` keeps a fixed sample of the subjects, chosen by a hash of the
subject, with all their triples in every file, about that many lines. Files repeat some
triples, so the engines hold fewer distinct ones, 41.1M at `50m`. Every slice contains
the smaller ones. Each scale has its own directory with its data, the engines' indexes
and `results/summary.md`. Downloads, slices and indexes are reused by later runs.
`--reload` rebuilds the indexes, and steps can run alone (`--steps load`,
`--steps "queries report"`).

The queries in `scripts/bench-billion/queries` are DBpedia-style lookups instantiated with
a fixed seed from the entities of the `10m` slice, in the manner of the DBpedia SPARQL
Benchmark, plus analytic queries over the whole dataset such as counts, group-bys, a
property path, and text and range filters. The benchmark's own templates are not copied,
because they were published without a license. `scripts/bench-billion/instantiate.py`
regenerates the queries.

The query phase checks every engine's answers with all selected engines up
(`scripts/bench-answers.py`), stops them, then runs each engine alone through a full
untimed warm pass, the warm timings (hyperfine), the cold timings and two queries under 16
concurrent clients, with RSS sampling. A cold timing is one run after a restart with the
engine's files evicted from the page cache, and `--no-cold` skips it. `SERVER_MEM_MAX`
applies the same per-server memory limit with swap disabled, and `CLIENT_CPU` pins timed
clients when set. Unfinished hyperfine files are kept as diagnostic artifacts and excluded
from generated records. Loads record their time, peak RSS (GNU `time`) and index size.
`LOAD_TIMEOUT`, for example `4h`, stops a load that takes longer, and the load then fails.

`--engines` also takes `jena` (TDB2 `xloader` and Fuseki), `oxigraph` and `fluree`. Fluree
is the release binary that the flake packages. Its bulk import reads a directory of
`.nt.zst` files, but version 4.2.2 fails on a file larger than its chunk size, so the load
step first splits the files into pieces of whole lines of at most 512 MB uncompressed
(`FLUREE_PIECE`), outside the timed load. Jena and Oxigraph store `xsd:float` literals as
values, so latitudes written with different precision that round to the same float are
one triple there and two in Sparkles and QLever, 3 triples at `50m`. `count-all` and
`predicate-counts` then have no majority answer and are not ranked.

### WatDiv

`scripts/bench-watdiv.sh` (`mise run bench:watdiv [scale] [workdir]`) runs the five
engines of `scripts/bench.sh` on WatDiv, the Waterloo SPARQL Diversity Test Suite. Its
20 basic query templates cover linear, star, snowflake and complex query shapes. Scale
factor 1 generates about 112,000 triples. The default of 100 generates 11.0 million,
of which 10.9 million are distinct. The workdir defaults to `.artifacts/bench-watdiv`.

WatDiv's generator is a C++ program, and its source is not part of this repository.
The script builds it with Nix from the WatDiv v0.6 release, which
`scripts/bench-watdiv/watdiv.nix` pins by checksum, against the nixpkgs revision in
`flake.lock`. The release seeds its random generators from the clock and reads the
system word list, so the build patches it to use a fixed seed and a pinned word list.
The same scale and seed always produce the same data and the same queries. The seed is
`WATDIV_SEED` and defaults to 1. The generator, the data and the queries are cached in
the workdir.

The generator often draws the same query instance more than once. The script keeps the
first five distinct instances of each template, and `--instances` changes the count.
The three complex templates have no parameters, so each of them has a single instance.
The engines load and serve the data exactly as in `scripts/bench.sh`, and every
engine's answer to every instance is compared before anything is timed.

`results/summary.md` gives each template's geometric mean over its instances. It then
gives the geometric mean of each category and of all templates. These rows only use
the templates that every engine answered correctly, so all engines are measured on the
same queries. `results/instances.md` lists every instance with its row count and
times. `ENGINES=""` only generates the data and the queries.

WatDiv may be used freely on the condition that publications cite G. Aluç, O. Hartig,
M. T. Özsu and K. Daudjee, "Diversified Stress Testing of RDF Data Management
Systems", ISWC 2014.

### Standard suites

`scripts/bench-sp2b.sh`, `scripts/bench-lubm.sh`, `scripts/bench-owl2bench.sh` and
`scripts/bench-bsbm.sh` (`mise run bench:sp2b`, `bench:lubm`, `bench:owl2bench` and
`bench:bsbm`) run SP²Bench, LUBM, OWL2Bench and the Berlin SPARQL Benchmark on the five
engines of `scripts/bench.sh`. They share `scripts/bench-suite-lib.sh`. Each one prepares
pinned data and a fixed query set. The shared code then loads the data into every engine,
starts the servers, checks every answer, times each query with hyperfine, and writes the
run manifest, the result record and `results/summary.md`. The answer check runs with every
server up. After it, the script stops them all and then starts, times and stops one engine
at a time, so each engine's queries and query mixes run with no other server running.

```sh
# small runs that check the setup
mise run bench:sp2b 50k
mise run bench:lubm 1
mise run bench:owl2bench 1
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 2000

# the runs of the published comparisons, on forge
mise run bench:sp2b 10m --cold-runs 3
mise run bench:sp2b 100m --cold-runs 3
mise run bench:lubm 100 --cold-runs 3 --jena-reasoners "rdfs owl-mini"
mise run bench:owl2bench 10 --jena-reasoners "rdfs owl-micro owl-mini"
# the rdfs materialization of LUBM(1000) alone, for F16's acceptance run
mise run bench:lubm 1000 target/lubm-1000 --engines "" --infer-profiles rdfs
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 10m
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 10m --usecase bi
SPARKLES_ALLOW_GPL_BENCHMARK=1 mise run bench:bsbm 100m
```

A published run needs a quiet host with nothing else running. The 10M and 100M runs need
`SERVER_MEM_MAX` set to the same limit for every engine and enough free disk for five
indexes of the data. At 100M triples SP²Bench needs a 14 GB N-Triples file, and its slower
queries can run into the 600 second timeout. A timeout is a result and is printed as one.

The options are the ones of `scripts/bench.sh`, which are `ENGINES`, `QUERIES`, `RUNS`,
`WARMUP`, `SKIP_LOAD`, `ANSWERS_ONLY`, `PORT_BASE`, `SERVER_MEM_MAX` and `CLIENT_CPU`.
`JENA_HEAP` sets Jena's heap and `JENA_STACK` optionally sets its per-thread JVM stack.
A larger stack increases potential memory use, so record it with the server cap.
`QLEVER_MEMORY` sets QLever's query-and-cache allowance, defaulting to `8G`; it is distinct
from the process scope's `SERVER_MEM_MAX`.
`COLD_RUNS=3` adds the cold measurement, a restart with an evicted page cache before each
sample. The suites default to the ports from 28300, and the long write harness to the
ports from 28400, below the ephemeral range.

Fluree's SELECT response to a TSV request uses plain fields without RDF string quotes.
Typed answer checks use JSON separately. Native endpoint times therefore include this
serialization difference and must not be described as format-matched Fluree ratios.
SPARQL TSV requires quoted string literals, as the
[W3C format specification](https://www.w3.org/TR/sparql11-results-csv-tsv/#tsv-terms)
defines. ASK requests use SPARQL JSON on every engine.

#### Timeouts

`MAX_TIME` is the longest a request may take, and each suite sets its own
default. The clients give up after `MAX_TIME`, and every server's query timeout is
`MAX_TIME` plus a margin of 15 seconds (`TIMEOUT_MARGIN`), so a server stops a query that
the client has abandoned. A run that fails after taking as long as `MAX_TIME` is recorded
as a `timeout`, whichever side stopped it.

#### Probes and restarts

After the start of each engine's server, every selected query runs
once untimed, and then hyperfine's warm-ups and timed runs follow. Every timing loop, in
these suites and in `scripts/bench.sh`, `scripts/bench-watdiv.sh` and
`scripts/bench-billion.sh`, also sends each query once more untimed just before hyperfine
runs it (`scripts/bench-probe.sh`). An engine whose request fails or reaches `MAX_TIME`
there is recorded with that one sample, as an `error` or a `timeout`, and hyperfine leaves
it out, so a query that cannot finish costs `MAX_TIME` once rather than 12 times. At the
large scales a suite with several slow queries still takes longer by up to `MAX_TIME` for
each of them and each engine. After a failure and after each query's timed runs, every
engine must answer a one-row query within 30 seconds. An engine that does not is
restarted, and `results/restarts.json` names it and the query after which it stopped
answering. This check exists because Fuseki 5.1 can answer its ping while every query
waits forever, after a `StackOverflowError` in `knows-reach` leaves TDB2's node table
cache deadlocked. WatDiv runs its engines together and cannot restart one alone, so there
such an engine is left out of the remaining queries and recorded as an error for them. A
server that is not running when a query is about to be timed, for example because an
earlier query ran it out of memory, is restarted first. A server that does not start, or
that stops answering and does not start again, is left out of the rest of the run, which
goes on with the other engines, writes the record and exits with status 1.

#### SP²Bench

The scale is the number of triples. The generator is SP²Bench v1.01, which is under the
BSD license. `scripts/bench-sp2b/sp2b.nix` builds it from the release, which it pins by
checksum, against the nixpkgs revision in `flake.lock`. The generator seeds its random
numbers with a constant, so a size always gives the same document. The 17 queries come
from the same release. The script converts the generated Turtle to N-Triples once with
`sparkles convert`, so all engines load the same file. Requests time out after 600
seconds.

The benchmark supplies `--max-result-mb 4096` unless `SPARKLES_ARGS` already selects a
response limit. This changes only the benchmark invocation; the production default is
1 GiB. At 10M, `q4` has 41,073,618 rows and a 1,955,839,207-byte TSV response, so a full
comparison needs the larger allowance rather than a row limit or truncated answer.

The `q4` and `q6` answer checks consume complete TSV responses using `row-sha256-v1`.
The versioned algorithm normalizes RDF terms and column names, preserves duplicate rows,
and hashes externally sorted row hashes with a 64 MiB sort budget. It refuses unsupported
blank-node or triple-term fields and ordered queries. The request deadline covers full
response consumption; offline sorting follows after that deadline has ended. Fingerprint
work is outside the timed HTTP requests. Legacy fingerprints and this algorithm cannot
vote together. Use a fresh results directory or recapture every selected peer when an
existing directory contains another algorithm for the same query.

Correctness checks and timings start one engine at a time. A failed answer check revives
a stopped server before later work. Every answer capture records bounded first and last
row previews, and failed requests classify timeouts, HTTP budget and format rejections,
transport errors and non-conformant TSV dialects such as Fluree's unquoted strings. After
all answer-check servers stop, `scripts/bench-sp2b.sh` invokes the
[source oracle](../scripts/bench-sp2b/oracle.py) to verify the pinned `q4`, `q5a`, `q6`,
`q8` and `q12b` query bytes, reconstruct their answers directly from the generated
N-Triples and write a bound version 1 `answer-validation.json` receipt alongside
`sp2b-oracle.json`. Captures whose fingerprint algorithm differs from the oracle's
receive a bound `algorithm-mismatch` verdict so the recorder and summary exclude that
cell cleanly without aborting peers. Result records carry the
full latency distribution (`min_ms`, `median_ms`, `p95_ms`, `p99_ms`, `max_ms`, `mean_ms`
and `stddev_ms`) together with structured resource limits in `settings.resourceLimits`. The
[qualification helper](../scripts/bench-sp2b/qualify.py) checks pinned Sparkles records,
answer captures, source-oracle output and raw timing summaries before writing a separate
derived record. Raw records stay unchanged, and independent-oracle qualification does
not claim majority agreement. The manual SP²Bench report identifies that proof method;
these derived records are not selected by the generic majority-screening renderer.

#### LUBM

The scale is the number of universities, where 100 gives about 13.4M triples. The
generator, UBA 1.7, and the univ-bench ontology carry no license text. The script
downloads them at run time, checks them against `scripts/bench-lubm/pins.tsv` and never
commits them. The 14 queries are in `scripts/bench-lubm/queries.txt`, written out from
the descriptions in the LUBM paper.

Several queries only return their complete answers with inference. The script therefore
materializes the data with `sparkles infer`, once with the `rdfs` profile and once with
the `owl-rl` profile, each on its own copy of the loaded data. `--infer-profiles`
(`INFER_PROFILES`) runs only some of them, which saves the disk of a second dump at 1,000
universities. For each materialization `results/inference.json` and the record get the
wall time, the peak RSS, the number of derived triples, the reasoner's own estimate of
its peak heap and its thread count from `sparkles infer --status`, and the SHA-256 of the
sorted derived triples. The digest lets two builds' closures be compared, and
`DERIVED_DIGEST=0` skips the sort it needs. The derived graph streams from
`sparkles dump` through `sort` into one pass that counts and hashes it, and the run stops
when the count differs from the derived triples that `infer` reported or the dump fails,
with the dump's errors in `logs/`. No copy of the derived graph is written, but `sort`
spills temporary files into the workdir that take about the size of the derived graph in
N-Triples. `INFER_THREADS` sets `--threads`. A Sparkles build that does not report the
peak heap gets `null` there, and its peak RSS still compares. Then the script dumps the
data with the inferred triples of `--profile` (default `owl-rl`), and every engine loads
that one file. The materializations are also printed as a table in `results/summary.md`,
or in `results/inference.md` when no engine is selected.

`--jena-reasoners` (`JENA_REASONERS`) also times Jena's rule reasoners on the same data,
choosing among `rdfs`, `owl-micro`, `owl-mini` and `owl`, the reasoners that Jena's
assembler names. Jena has no command that writes a closure, so `sparql` counts every
triple of an inference model over an in-memory copy of `base.nt`, which makes the forward
and backward rules derive everything. The same count without a reasoner measures the start
of the JVM and the parse of the file, which is recorded apart. Each run is limited to
`JENA_REASON_TIMEOUT` seconds (default 3600) and a heap of `JENA_HEAP` (default 8G), and
a run that hits a limit is recorded as `timeout`, `oom` or `error`. Jena's closure
counts cannot be compared with Sparkles' derived triples, because its rule sets derive
other triples, such as `rdfs:Resource` types and `owl:sameAs` of each individual with
itself. Fluree's documentation describes query-time reasoning with RDFS, OWL 2 QL, OWL 2
RL and Datalog profiles, but the script does not turn it on, so Fluree also answers over
the materialized file. QLever and Oxigraph have no reasoner.

#### OWL2Bench

The scale is the number of universities. The paper's datasets have 1, 2, 5, 10, 20, 50,
100 and 200 universities, and 1 university gives 54,815 triples of TBox and ABox. The
generator and the TBoxes are Apache-2.0, and the 22 queries are a Zenodo record under
CC-BY-4.0. The script downloads both at run time, checks them against
`scripts/bench-owl2bench/pins.tsv` and never commits them. The pinned generator is the
jar of 2020 that made the paper's datasets, run with seed 1 on Java 8 from nixpkgs. The
jar of July 2026 writes its ABox in another namespace than its TBoxes, so no TBox axiom
applies to its data, and the script refuses data generated that way. Two generations of
the same scale give the same file. The script uses the OWL 2 RL TBox and runs the 18
queries whose profile list in the query record contains RL. `queries/profiles.tsv` in the
workdir lists all 22 with their profiles. Materialization, the Jena comparison and the
query comparison work as for LUBM, with `owl-rl` as the only default profile.

The OWL 2 RL closure grows faster than the data. At one university, 1.31 million of the
1.40 million derived triples are `hasSameHomeTownWith`, a symmetric and transitive
property whose closure is a clique per home town, and query q20 returns all of them. The
larger scales are therefore run one after another until a run fails on its limits, and
that failure is a result.

#### BSBM

The scale is a product count or a size such as `10m`. The sizes `1m`, `10m` and `100m`
use the product counts of the datasets that BSBM publishes, which are 2,785, 28,480 and
284,826 products, from the V2.0 specification for 1m and 100m and the 2013 V3.1 results
for 10m. Other sizes get 2,848 products per million. The generator makes about 360 triples
per product, so 2000 products give about 725,000 triples, and the manifest records the
triple count of the data that was generated. The BSBM tools are GPL-3.0, so the script
runs them only when `SPARKLES_ALLOW_GPL_BENCHMARK=1` is set. It downloads them into the
workdir, checks them against `scripts/bench-bsbm/pins.tsv` and runs the generator and the
test driver as separate processes. The generator uses forward chaining and its default
seed. The test driver draws its query parameters from the generator's output with a fixed
seed.

The script runs the driver once against a stub endpoint, on a free port from the kernel,
to record the queries of its own query mixes, and it keeps three distinct instances of
each template. The answers to these instances are compared across engines before timing,
except for the DESCRIBE query, whose result the SPARQL specification leaves to the engine.
When a query with an ORDER BY on plain variables also has a LIMIT or an OFFSET, the check
sends a second, untimed request one row wider on each side of the cut. The rows that tie
with the row past the cut may legitimately differ between engines, so when that second
request shows a tie across the cut, the comparison leaves those rows out and compares only
their key values. Each instance is then timed, and the record pools the instances of a
template into one result.

After that, the driver itself runs the query mix against each engine with 1, 4 and 16
clients (`--clients`) after 50 warm-up mixes and 500 measured ones, and the record gets
its query mixes per hour. The driver does not look at what a query returns, so a failing
or wrongly answering engine would look fast. A run in which the driver exits with an error
is recorded as `error`. Each engine, mix and client count has a wall budget of
`BSBM_MAX_TIME` seconds, defaulting to 1800, separate from the request timeout, because
the driver can continue after a request timeout. At the wall deadline the harness
terminates the driver's process group, allows up to `BSBM_KILL_AFTER` seconds to exit,
defaulting to 5, and kills surviving processes. The interrupted run records `timeout` and
its reason without a throughput value, then the harness checks the server and continues
with the next client count. Runs with per-query timeouts inside the driver XML also record
`timeout` with a null throughput value and list the timed-out query numbers. The wrapper
captures each driver log and extracts completed warm-up and measured mix counts, the last
completed measured mix index, query-mix execution latency percentiles from the same timing
population as the driver XML, a structured `failure_class` and a bounded error excerpt.
Logged request errors also invalidate throughput even when the driver exits with status
zero, and non-finite XML metrics are refused. The result record keeps both limits, the mix
counts, the client counts and structured `resourceLimits` in its settings.

Afterwards the average result count of each query is compared across the runs in which the
driver succeeded without a timeout. Each engine counts once, and runs with different mix
counts are not compared with each other. Averages that differ by at most 0.05 or 1% count
as equal, because the driver's averages of the same queries differ in the last digit
between client counts. Equality within that margin is not transitive, so when two values
have the most support but different supporters, the query is not judged. A run that
differs from the majority is recorded as `answer-disagreement` with the numbers of the queries
that differ, and a failed run keeps its `error` or `timeout`. For DESCRIBE and CONSTRUCT
queries the driver counts the bytes of the RDF/XML it receives, which differ between
engines that return the same triples, so those queries are left out of this comparison. A
server that stops answering during a driver run is restarted before the next one.

The driver runs with `-Dhttp.keepAlive=false`, so every request opens a new connection, as
the curl and `oha` requests of the other measurements do. With Java's default keep-alive,
QLever's answers on a reused connection wait for a delayed TCP acknowledgement, which in a
smoke run with 500 products cut its query mixes per hour from 2,702 to 1,666.

The driver asks for DESCRIBE and CONSTRUCT results as RDF/XML only
(`Accept: application/rdf+xml`) and stops at the first request that fails. QLever 0.5.48
writes no RDF/XML. It answers such a request with 406 Not Acceptable and lists the
formats it supports, which for these queries are Turtle, N-Triples, CSV, TSV and its own
formats. The Explore mix has a DESCRIBE (query 9) and a CONSTRUCT (query 12), so QLever
cannot run it. Before the standard mix, the script sends each engine the first DESCRIBE
and CONSTRUCT instance as the driver would. An engine that refuses with HTTP 406 or 415 is
recorded as `error` with failure class `unsupported-response-format` for the standard mix,
while probe timeouts record `timeout` and transport or server errors keep their own
failure classes; the standard mix is not run on it. A second mix, `explore-mix-select` in `results/qmph-select.json`, leaves
those queries out through the driver's own `ignoreQueries.txt` and runs on every engine.
The driver still draws the parameters of the skipped queries, so the other queries are
the same instances in both mixes. This mix compares all five engines, and the standard
mix compares the engines that answer in RDF/XML. Neither the queries nor the driver are
changed, and no engine's answers pass through a proxy.

`--usecase bi` runs the Business Intelligence use case instead of Explore. It has no
DESCRIBE or CONSTRUCT query and runs only its standard mix. The Explore and Update mix is
not run. BI runs retain raw JSON answers by default and run
`scripts/bench-bsbm/bi-answer-oracle.py DATASET.nt QUERIES RAW --json answer-validation.json`
after the answer-check servers stop. The tool streams the source triples to compute q4
feature price-ratio bounds, q5 country review-count and average-price bounds, q6 reviewer
means and HAVING bounds, and q7 offer counts, cutoff ties and country exclusions. It
refuses query shapes outside those templates. Numeric float, double and decimal q4, q5 and
q6 values within the binary32 summation bounds are equivalent for ranking. This does not
establish RDF datatype conformance. Every legal q7 tied cutoff selection is accepted. The
standalone `scripts/bench-bsbm/bi-float-oracle.py DATASET.nt QUERIES RAW` tool remains
available for direct q4 and q5 inspection.

The version 1 validation receipt records the source SHA-256, query SHA-256, raw response
SHA-256, answer fingerprints and verdict. The recorder checks its source digest against
the manifest and its query digest and all fingerprints against the answer capture before
using a verdict. The summary uses the same checks. A stale or unsupported receipt stops
the run. Missing bodies from failed requests produce no verdict. Invalid JSON or result
bodies are marked `capture-error` without an acceptance verdict, while valid peers
are still checked. A fingerprintable response with an invalid SELECT shape gets a bound
failed verdict so it cannot stop recording or pass the check. Their existing request errors remain in the result record. These checks apply only to the fixed instances, not every parameter generated by
the throughput driver.

### Long write runs

`scripts/bench-longwrite.sh` (`mise run bench:longwrite [data] [workdir]`) runs an hour
or more of concurrent reads and writes against each engine of `scripts/bench.sh` in turn,
with compaction under load. The data is a person count for `scripts/gen-data.py` (default
1,000,000, which is 10.5M triples), an N-Triples file, or a directory of `.nt.zst` files
such as a slice of `scripts/bench-billion.sh`, which is decompressed once. Every engine
loads the same file. A workdir keeps the data it was made with and refuses other data.
Every engine then answers the readers' queries on its loaded store. An engine whose
answers differ from the majority is recorded as `answer-disagreement` and not run, and one that
fails a query is recorded as `error` and not run, unless `IGNORE_ANSWERS=1` is set. A
majority needs three engines, so when two engines disagree both run and the script says
so. Then, for one engine at a time, the script copies its store, serves the copy and
runs `scripts/bench-longwrite/longrun.py` against it for `--seconds` (default one hour).
The intended runs are one hour per engine on the 10.5M store and one four-hour run of
Sparkles on the same store.

```sh
mise run bench:longwrite 20000 target/lw-smoke --engines sparkles --seconds 120   # smoke
mise run bench:longwrite                                    # 10.5M, five engines, 1 h each
mise run bench:longwrite 1000000 target/lw-4h --engines sparkles --seconds 14400   # 4 h
mise run bench:longwrite ~/.cache/sparkles-bench/billion/50m/data target/lw-dbpedia \
    --engines "sparkles qlever oxigraph"                    # the DBpedia 50M slice
```

The load generator starts 16 reader processes (`--readers`) and one writer
(`--writers`). The readers run a fixed set of short queries in rotation, from
`scripts/bench-longwrite/synthetic.txt` for the synthetic data and from
`scripts/bench-billion/queries` for DBpedia. Each writer inserts and deletes triples of
its own, `<http://example.org/lw/w/n> ex:lwValue "n"`, one at a time or 100 at a time,
with a fixed seed, and deletes only while it holds more than 200,000 of them, so the data
stays near its size while every commit leaves work for compaction. `--write-rate` paces
the writers. Without it each writer sends its next request when the last one is
answered. Every request opens a new connection, as the rest of the harness does. After
an error a reader or writer waits 10 ms, doubling up to one second, before it tries
again. A writer keeps at most 100,000 triples whose writes failed as uncertain and counts
the rest as overflow. On a host with 4 or more CPUs the load generator runs pinned to the
last quarter of them (`CLIENT_CPUS`), and on a smaller host it is not pinned. The
generator runs in its own session under a time limit of the run plus 15 minutes, its
workers exit when it dies, and the script kills the session when it exits.

A monitor samples the server every 5 seconds. It reads the RSS, the disk space allocated to
the store, the write requests completed by the block device that holds the store, the
flushes completed by the whole disks under that device, and for Sparkles the `compaction`
object of `/$/stats/bench`, whose `last` entry gives each compaction's start, kind,
duration and writer lock time. `results/longwrite.json` gets one entry per minute with the
committed writes and triples, the write and read p50 and p99, the errors and timeouts, the
RSS, the disk use, the device counters and whether a compaction ran. The disk space is read
by a separate thread every 60 seconds (`--disk-every`), because `du` over a large store
can take longer than a sample. The summary gives the median of the per-minute values from
the second minute on, since the first minute starts on a cold read set.

The device counters separate the durability classes of X06 §5.1. The device and its disks
carry every process's I/O, so before the run the monitor counts them for 60 seconds with
the server idle (`BASELINE`), and the summary reports the run's counts net of that rate,
per committed write request. With one writer, an engine that synchronizes each commit
makes at least one device write per commit, made durable either by a flush or by a write
with forced unit access, which the kernel does not count as a flush. Sparkles writes its
log with `O_DIRECT` and `O_DSYNC`, so in a one-minute smoke run it made 1.6 device writes
but only 0.03 disk flushes per commit. With several writers, group commit lets commits
share one write, so the ratio is read from a single-writer run. The summary shows both
ratios, and the flushes alone do not decide the class. The kernel counts flushes only on
whole disks, not on partitions or device-mapper nodes, so the monitor follows the store's
device down to its disks through `/sys/block`. On an LVM volume, 500 `fdatasync` calls gave
500 flushes on the NVMe disk and none on the volume.

After the run the script compares the engine's `lwValue` triples with the state the
writers were told about, reading SPARQL JSON results. A write that failed leaves its
triples uncertain, and the check accepts them either way. A value that is not the plain
or `xsd:string` literal the writer sent counts as extra. Then the script kills the server
with SIGKILL, starts it again, which replays the engine's log, and checks again. Last, it
stops the server normally, starts it and checks a third time. Both restarts record the
time from the start to the first answered query, so the summary gives the recovery time
after the SIGKILL beside the time of a normal restart. A server that does not start is
recorded as a failed check and the run goes on to the next engine. Sparkles runs with
automatic compaction at its defaults. TDB2 is not compacted, because its compaction needs
the server stopped or an administrative request, so its disk growth is reported instead.
QLever keeps updates in memory, and its checks after the restarts fail by design. Its RSS
can grow past the host's memory, 27 GiB after about 2,300 write requests in a one-minute
smoke run on 210,000 triples, so a long run sets `SERVER_MEM_MAX` to keep an engine that
outgrows its limit from taking the host down, and such an engine gets the status `error`.
The servers' logs are copied to `logs/` before each store copy is removed.

Each engine gets a status. It is `error` when the state check failed or could not decide,
when no write succeeded, when more than 1% of the reads or writes failed, when the server
went away during the run, or when a `synced` or `written` engine lost acknowledged writes
after the SIGKILL or the restart. It is `answer-disagreement` when the engine was not run because
of its answers, and `ok` otherwise. `results/summary.md` has one row per engine with the
status and the checks, and `results/record.json` one `longrun` result for the writes and
one for the reads.

### Result records and regressions

`scripts/bench-record.py` writes and checks the common result record that the standard
suites produce, and `scripts/bench-regressions.py compare` compares records.
`results/record.json` of a suite run holds one entry per engine, query, mode and client
count with the samples in milliseconds, the median, the p95, the answer fingerprint and
whether it agrees with the answer check, a status of `ok`, `timeout`, `error`, `oom`,
`answer-disagreement` or `wrong-answer`, and for write results the durability class. A long write run has the
mode `longrun`, which needs record version 2. Its samples are the per-minute medians
from the second minute on, and its write result carries the per-minute series, the
compactions, the state checks and the reasons for its status. `compare` refuses a record
whose version it does not know. New records use version 3. Versions 1 and 2 remain
readable. An unresolved majority mismatch has status `answer-disagreement`. Only a failed
independent data oracle gives a new result status `wrong-answer`.

`results/manifest.json` next to the record holds the commit of the checkout that holds the
scripts, the Sparkles binary's checksum and, when the caller sets `SPARKLES_COMMIT`, the
commit it was built from. It also holds each engine's version, binary checksum and
license, with the store path for an engine from nixpkgs, the host's CPU, memory, disk
model, kernel, file system and mount options, the memory limit, the client CPU, the data
checksums and the start and end times.

`bench-record.py build` also reads the results directory of `scripts/bench.sh`, and
`--pool-instances` merges instance names such as WatDiv's `L1-3` into one result per
template. `bench-record.py validate FILE` checks a record against the schema in its
header. `build --reuse ENGINE=MANIFEST` carries an engine's results over from an earlier
run whose manifest is MANIFEST, after it checks that the host and the engine's version
and checksum are unchanged, and names the engine under `manifest.reused`.
`manifest --data-path PATH|LICENSE|PARAMS` names an input by its base name, for inputs
whose names contain `=`.

```sh
scripts/bench-record.py build --suite synthetic --scale 10.5m --results .artifacts/bench/results \
    --manifest .artifacts/bench/results/manifest.json --out docs/benchmarks/2026-11-01-synthetic-forge.json
scripts/bench-regressions.py compare docs/benchmarks/2026-11-01-bsbm-explore-forge.json \
    docs/benchmarks/2026-11-15-bsbm-explore-forge.json
```

`compare` takes two or more records, oldest first, and pairs results by suite, scale,
engine, query, mode and clients. For every pair it prints the ratio of the medians and
whether the sample ranges overlap. A Sparkles result is a regression when its median is
more than 10% slower and the ranges do not overlap, or when it is more than 5% slower in
two comparisons in a row. Throughput results (`qmph` and `qps`) have no samples, so they
are compared by ratio with the same two thresholds, and a drop is the bad direction. A
changed answer fingerprint and a result that stopped being `ok` are always reported. The
exit status is 1 when anything is reported, so a refresh script can stop on it.
`mise run test:bench-scripts` runs the tests of both tools.

### Rewrite gates

Five gates guard the engine rewrites of the unified executor, roadmap item 453, and of
the storage consolidation, item 455. Each gate has a mise task that writes a gate record,
and each has a recorded baseline under `docs/benchmarks`. A change to an executor path,
an incremental-view path, the reasoner's query path, a vocabulary reader or the WAL
reader runs the gates it touches, compares their records with the baselines and reports
the comparisons.

| Gate | Task | Host | Baseline |
|---|---|---|---|
| Eager-against-cursor matrix | `mise run bench:executors` | forge, alone | [Synthetic results](benchmarks/synthetic/RESULTS.md#eager-against-cursor-matrix) |
| W3C suites under streaming execution | `mise run test:w3c:streaming` | any | [Engine results](benchmarks/engine/RESULTS.md#w3c-suites-under-streaming-execution) |
| Incremental view maintenance | `mise run bench:incr` | forge, alone | [Writes results](benchmarks/writes/RESULTS.md#incremental-view-gate-baseline) |
| Derivation on demand and RDFS on read | `mise run bench:reasoning-latency` | forge, alone | [Reasoning results](benchmarks/reasoning/RESULTS.md#query-time-reasoning-latency) |
| Instruction counts of vocabulary scans and WAL replay | `mise run bench:insn` | forge or atlas | [Engine results](benchmarks/engine/RESULTS.md#instruction-counts-of-vocabulary-scans-and-wal-replay) |

`scripts/bench-gate.py` writes and compares the records. A gate record holds the host, the
build's commit and hash, the settings, a list of metrics and a list of checks. Each metric
has a key, a value, a unit and whether lower or higher is better, and most keep their
samples. A check is a condition that must hold, such as matching answers. A check can
carry a fingerprint, such as an answer's row count and hash, which must also equal the
baseline's, so that a change that breaks both executors alike still fails. A gate that
runs its harness in several processes records each metric's median over the processes
and their range. The record has a version, and the tool refuses a version it does not
know.

```sh
scripts/bench-gate.py compare docs/benchmarks/synthetic/runs/2026-11-01-executor-matrix-forge-6cd4b67e/record.json \
    .artifacts/bench-executors/<time>/record.json
```

Each record also keeps the `SPARKLES_` environment variables that switch the engine at
run time, such as `SPARKLES_DISABLE_OPTIMIZATIONS`, as a workload setting, the
reasoning record keeps digests of its LUBM queries and generator, and the incremental-view
and instruction screens write a `workload` check whose fingerprint covers their generated
data, their views or commits and a version string that a change to their cases bumps.

`compare` first reads both records whole and refuses one with a value that is not a
finite number or a metric or check that appears twice. It then checks that the two
records measure the same workload. It refuses records whose suite, scale, workload
settings, host, compilers, build configuration or metric units differ, and
`--allow-different` compares them anyway and lists the differences. The W3C record
depends on neither the host nor the compiler.

The compilers are those that the harness binary's ELF `.comment` section names, such as
rustc, GCC or Clang for the linked C code and the linker. The build configuration is the
output of `scripts/bench-gate.py build-config` in the build's environment. It holds the
workspace's release profile, the profile, build, target and `[env]` settings of every
Cargo configuration file that applies, including those under `CARGO_HOME`, the
environment variables that override them, such as `CARGO_PROFILE_RELEASE_LTO`,
`CARGO_INCREMENTAL` and `RUSTFLAGS`, and the digest of Boxington's effective build policy
that `scripts/mbx-policy-key.py` prints. A candidate is therefore built with the
toolchain and settings of its baseline. The forge baselines were built inside
`nix develop`, whose GCC differs from the host's, so run the gate tasks there too. The
gate tasks record the compilers and the build configuration themselves when they build.
A prebuilt binary for the matrix needs `--build-config` with that command's output from
its build environment, and a record without it cannot be compared.

The build configuration records Boxington's policy but not whether a build reused learned
incremental state, which timed binaries leave off, so `compare` cannot refuse a pair in
which one side reused it. [Item 677](ROADMAP.md) tracks recording it.

`compare` then pairs the metrics by key. Each ratio is oriented so that a value above 1 is
a loss, and a metric is flagged when its ratio reaches 1 plus the baseline's threshold.
When both records hold a range over several processes, a flagged metric also needs the
candidate's range to lie entirely on the losing side of the baseline's. A metric or check
of the baseline that the candidate lacks, a failed check of the candidate and a changed
fingerprint also fail the comparison, and the exit status is then 1. `--threshold`
overrides the threshold, `--keys REGEX` selects metrics and `--floor V` leaves out metrics
whose baseline value is below V. Neither option leaves out a check, so every answer check
counts in every comparison. The thresholds are 5% for the matrix, with no allowance for
queries under 0.3 ms as X14 requires, 10% for the incremental-view and reasoning timings,
and none for the instruction counts and the W3C counts.

A comparison against a baseline recorded on another day carries the host's run-to-run
noise. A metric that a timing gate flags is therefore measured again in an interleaved
A/B of the baseline build and the candidate on the same host, and it counts as a
regression only if the A/B confirms it. For the matrix, `scripts/nsc-bench-remote.sh`
runs that A/B with `EXECUTION` set to the flagged mode, and
`bench:remote --executor boat:bx_ID` with `--execution` does the same on a Boat worker
for a first screen. A confirmed slowdown that a
change accepts gets its own roadmap item, as for every gate. The W3C counts do not depend
on the host, and the instruction counts are compared by their ranges over five
processes, so their comparisons stand without an A/B.

#### The eager-against-cursor matrix

`mise run bench:executors` builds this checkout's release server and runs
`scripts/bench-executors.sh` on it, which runs the 31 queries of `scripts/bench.sh` with `execution=eager` and with `execution=streaming` at 1.05M and
10.5M triples, with 12 Rayon threads and with one. Each of the four cells runs
`scripts/nsc-bench-remote.sh` on this host, with one binary, one shared store and two
variants that differ only in the execution mode. Two rounds of eager, streaming,
streaming and eager each start a fresh server, and each server answers every query 3
times untimed and 10 times timed. The one-thread cells pin the server to CPU 2 and the
client to CPU 4 with idle-priority spinners. A cell of T threads pins the server to CPUs
0 to T−1 and the client to CPU T without spinners, which on forge puts the server on the
six performance cores and their hyperthreads and the client on an efficiency core.
Before the first timed request, each mode's sorted TSV answer to every query is
checksummed, and the record has a check per cell and query that both modes agree. For a
query whose ORDER BY lists projected variables, the check also covers a digest of those
key columns in the returned order, which rows that tie on the keys cannot change. For an
ORDER BY on an expression, such as that of `expr-order-key`, the digest covers every row
in the returned order, which suits a total order and may reject a correct answer whose
ties come out in another order. For a LIMIT without ORDER BY, such as `export-500k`,
whose rows may be any rows of the full answer, the check compares the number of rows,
the number of distinct rows and the header. Because `export-500k` returns plain triples, every one of its rows must also be a
triple of the input data. For every other query without an ORDER BY the number of
distinct rows and the header are part of the check too. Every timed
`application/x-sparkles+json` answer is kept and, after the query's timed requests,
digested with its query type, its variables, its sorted rows and, under an ORDER BY, its
order. The record checks that every timed answer of every process and both modes has one
digest and that its row count matches the TSV answer, so a warmed path that returns other
rows fails. A response byte-identical to one digested before reuses that digest. Each cell
runs with an environment cleared down to `PATH`, `HOME`, `TMPDIR` and `LANG`, so
that no inherited setting changes what the cell measures. The record's settings hold
digests of the query files, of `scripts/gen-data.py` and of each scale's uncompressed
data, so a comparison refuses a matrix run on other queries or other data.

Each query gives the median of the server's `execMs`, under keys that end in `/exec`, and
of curl's wall time, under keys that end in `/wall`, for each mode. A streamed answer's `execMs` counts the time spent
making batches and leaves out the time spent writing them, so the wall time is the
end-to-end measure for large answers such as `export-500k`. The one-thread cells have a
wall-time floor of about 2 ms from the pinned server's own threads sharing one CPU, so
their execution time is the measure for short queries. A run takes about two and a half
hours on forge, most of it spent digesting the large timed answers. The script refuses to
start while a compiler or a server runs, so take the host's locks first. The task also accepts a prebuilt binary, whose record then needs
`--build-config` with the output of `scripts/bench-gate.py build-config` from that
binary's build environment, since a record without a build configuration cannot be
compared.

```sh
flock ~/lanes/.bench.lock flock ~/lanes/.heavy.lock mise run bench:executors
scripts/bench-gate.py compare BASELINE .artifacts/bench-executors/<time>/record.json --keys '/exec$'
scripts/bench-gate.py compare BASELINE .artifacts/bench-executors/<time>/record.json --keys '/wall$' --floor 5
```

The X14 decision gate allows no query 5% or more slower at 12 threads. For the executor
merge, the oracle of each query is the faster of the baseline's two modes, since one
merged executor replaces both. A cell's summary lists streaming over eager for every
query. `scripts/bench-gate.py compare BASELINE CANDIDATE --best-of eager,streaming`
scores every candidate key against the faster of the baseline's two modes for its cell,
query and metric, and a baseline that lacks either mode for a key fails the comparison.

`--modes` gives the binary other execution modes, such as `--modes "eager collect"` for a
diagnostic mode of a test build. Two modes run in rounds of A, B, B and A, and any other
number runs every mode in order and then in reverse. The record's keys name each mode.

With `--base BASE_BINARY`, the run is an interleaved A/B of two binaries in four arms.
The base binary runs with `execution=eager` and with `execution=streaming`, and the tip
binary runs with no execution field, as clients send by default, and with
`execution=streaming`. `--base-modes` and `--modes` change those lists, where `default`
stands for no field, and the two lists must be of one length so that each base arm pairs
with a tip arm. Each binary loads its own store, which its own arms share, since the
two binaries may differ in their store format. A round alternates the binaries as
base-eager, tip-default, base-streaming and tip-streaming, then runs the four in reverse,
and the next round starts with the tip, so each binary takes each position equally often.
The round count must be even. Every arm's answer to every query must agree, every timed
request of every arm must have one digest of its native answer, and the record holds both binaries' hashes, commits, compilers and build configurations. The
script refuses two binaries from different compilers or build configurations unless
`--force` is given. Scoring the run compares the tip arms of the one record with its base
arms, and comparing the arms of two binaries requires both to have a known and equal
toolchain.

```sh
flock ~/lanes/.heavy.lock mise run bench:executors --base BASE_BIN --base-commit BASE_REV \
  --base-build-config "$BASE_CONFIG" --commit TIP_REV --build-config "$TIP_CONFIG" TIP_BIN
scripts/bench-gate.py compare .artifacts/bench-executors/<time>/record.json \
  --best-of base-eager,base-streaming --keys '/exec$'
```

A run of four arms takes about twice as long as a run of two. The four-arm form decides
between two builds on one host only, and its records are not compared with records of
another host.

For queries under 0.3 ms, `scripts/x08-gates/latency.sh --base BASE_BIN --tip TIP_BIN
WORK` applies the Intel rule after `scripts/x08-gates/prepare.sh WORK`. It runs the base
against the tip, the tip against the base and the tip against itself, one Rayon thread
each, with at least ten rounds of A, B, B and A and 300 timed requests per query and
server by default. By default the base and tip binaries each load their own store in `tip-second` and
`tip-first` so format-changing comparisons succeed, while `same` shares one store.
Passing `--share-store` serves both binaries from one shared store in all three runs
when their store formats match, as X14's Intel rule specifies. `--base-execution` and `--tip-execution` set each binary's execution
field, and `--queries` takes names from `WORK/queries` or paths to other query files,
such as ASK shapes, whose file names must differ. Each run checks the untimed TSV answer
of each binary and a digest of every timed native answer, and `answers.py` fails the gate
when they disagree. For a LIMIT without ORDER BY only the row count, the schema and the
number of distinct rows must agree. A decisive run needs both binaries' build
configurations, given with `--base-build-config` and `--tip-build-config`, and refuses
binaries of different or unknown compilers or configurations. `--force` makes the run a
diagnostic one that says it decides nothing. Each run starts the servers from a cleared
environment.
`combine.py --labels base,tip` estimates the tip's time over the
base's with the position bias cancelled. A query passes when the upper end of the ratio's
95% interval is at most 1.02 or its median added time is at most 0.5 µs.

#### W3C suites under streaming execution

`mise run test:w3c:streaming` runs the `streaming_` tests of
`crates/sparkles-core/tests/w3c.rs`. They run the SPARQL 1.0, 1.1 and 1.2 query
evaluation tests, Jena's CDT and property function tests and, with the `geo` feature,
Oxigraph's GeoSPARQL tests as `execution=streaming` runs a query, through cursors of
4,096 rows that fall back to eager execution for the operators they do not stream. The
same known-failure lists apply as in the default run. Each suite prints its passes,
failures, the queries that needed eager fallback and how many of the failures are on its
known-failure list, and the task writes these into a gate record. A failure that is not
on the list, more fallbacks or fewer passes fail the comparison. `mise run test`, and with
it CI, runs these tests too. The `sparql_query_cursors_` tests run batches of 1, 2 and 3 rows.

#### Incremental view maintenance

`mise run bench:incr` runs every ignored test of `crates/sparkles-incremental/tests/incr_bench.rs`
in release mode with `INCR_BENCH_JSON` set, so that each measured value is also written
as a JSON line, and turns the lines into a gate record. It runs five processes by
default, and `--processes` changes their number. The values are the build, query and pass
times of five views, write latency and catch-up with 0, 10 and 100 views, the commit
path with nothing subscribed and with a live query, a breakdown of a pass and the rounds
of views over inferred data. Four views with property paths over a tree of units add their
build, query, pass and state values under `paths/`, with the workload fingerprint
`paths/workload`. Outside the timed intervals, each view's maintained rows are
checked against its query evaluated again at the same commit, the views with commits
behind them are checked to have caught up, and the commit path is checked to have
committed every write. `--people` sets the size, 200,000 people by default, and
`--threads` sets the `RAYON_NUM_THREADS` of every process, 12 by default. Both are
workload settings that a comparison requires to match. A run takes about three minutes on
forge.

#### Derivation on demand and RDFS on read

`mise run bench:reasoning-latency` runs the example
`crates/sparkles-reasoner/examples/reasoning_latency.rs`. It generates LUBM-style data of
10 universities by default, about 1.3 million triples, with the generator of the
`lubm` example, and materializes one store with the rdfs profile and one with owl-rl. It
then runs the 14 LUBM queries of `scripts/bench-lubm/queries.txt` in process, with the
result cache off. For each profile it times the materialized store, derivation on demand
with `nocache` and derivation on demand with its tables cached, and for rdfs also RDFS on
read with the schema of the default graph. Each mode's answer to each query is checked
against the materialized answer of its profile before the timed runs, and the answer of
every timed run is checked again after its timer stops, so that a cached path that
returns other rows fails the gate. Five rounds visit the modes in a rotated order with
three timed runs each. `--universities`, `--rounds` and `--reps` change these numbers,
and `--threads` sets `RAYON_NUM_THREADS`, 12 by default. The metrics are the median of each
query and mode and each profile's materialization time. Each answer is fingerprinted with
a stable hash, so the comparison also checks that every mode still returns the
baseline's answers. Demand may derive up to 2³² facts per query, far above the server's
default limit of a million, which the broad OWL RL queries pass at ten universities.

#### Instruction counts of vocabulary scans and WAL replay

`mise run bench:insn` runs `crates/sparkles-core/tests/insn_screen.rs`, which counts the
user-space instructions of the calling thread with the CPU's performance counters. It
needs Linux and `kernel.perf_event_paranoid` at 2 or less, and it opens a counter on each
core type of a hybrid Intel CPU and adds them. For a front-coded and an FSST-coded
vocabulary of a store of 20,000 items, it counts opening the vocabulary, a
full scan, decoding every seventh id in order, 50,000 random lookups by id, the same
lookups through the checked decoder that a cursor uses, lookups of present and missing
keys and prefix ranges. It also counts opening a store without a
write-ahead log and with 2,000 commits in it, and the difference, which is the cost of
replaying them. Five historical reads of that store count `snapshot_at` of a commit a tenth of
the way into the log, which replays forward from the base, and of one nine tenths of the
way in, which replays backward from the head. The same two reads run again under a memory
cap, and a fifth read of a pinned commit after a compaction scans the sealed
generation's log with the uncontrolled cursor. Each read opens a fresh copy of the store
outside the counted interval. Each case runs five times and reports the median, and the task runs the
screen in five processes. `--items`, `--commits`, `--reps` and `--processes` change these
numbers. Every counted result is
checked against an expectation that the screen computes another way. Before the counted
runs, the ids and keys of the ordered and random reads and the ids of the present keys are
compared in full with a scan of the vocabulary. Every reopened store is checked against
the commit, quad count and a digest of every quad it had before it was closed. The
counter covers the calling thread, so each case also checks that the process's other
threads, including threads that ran and exited, used no more than 20 ms of CPU time in
all of its runs, as the process and thread CPU clocks measure it. Each case first waits
until the other threads are idle. It also checks that the counters were never
multiplexed with other events during the counted interval. The counts of one process
repeat to within a tenth of a percent, except for the vocabulary opens of a few tens of
thousands of instructions, which vary by a few percent. A few cases move by up to 11%
between processes with the addresses their data lands at, which is why the gate compares
ranges over processes. The screen takes about half a minute on forge after its build.

### Explicit remote executors

`mise run bench:remote --executor boat:bx_ID A B` uses an admitted warm Boat worker.
`bench:remote-writes` and `bench:jena-remote` expose the matching write and Jena commands.
Their [admission and transport contract](REMOTE-EXECUTORS.md) keeps lifecycle ownership
separate from workloads. Both arms and all flagged-query reruns stay on one isolated
worker with matching binaries, compiler and runtime configuration. Always name the
worker with `--executor`. `bench:remote` and `bench:remote-writes` refuse to start
without it, and `bench:jena-remote` still falls back to the retired Namespace executor
of the shared screen script. Small smoke workloads establish transport and correctness only. Published
numbers still come from the benchmark host.

The batch query screen runs on a quiet Intel host, `atlas` or `forge`, under the host's
locks with nothing beside it, and it is the screen of record. Both arms and the reruns of
its flagged queries stay on that host. A screen through `bench:remote` on a Boat worker is
approximate and decides nothing, because one binary timed against itself on a Boat worker
moves far more between server processes than the screen's 3% same-binary bound allows.

### Timing runs on an Intel host

`scripts/timing-kit.py` stages, checks and queues an interleaved timing run on `atlas` or
`forge`. `stage` builds one run directory for `scripts/nsc-bench-remote.sh` from a base
binary and one or more tips. Tips that share the base, the data, the queries and the
settings are timed in one run, in which every round runs the palindrome of the variants
and the base's server processes serve every pair. Each pair gets its own summary, its own
same-binary validity and its own verdict, but pairs that share base processes are not
independent of each other. Groups with different data or queries are separate stages that
one unit runs in turn.

`preflight` refuses a stage before the host is booked when its server and client lack
their own explicit CPUs, when the busy loops that keep those CPUs awake are off, when a
round runs a variant fewer than twice, when fewer than three control queries of at least
0.3 ms are staged, when a pair mixes request clients or when a binary does not match its
hash. With `--host-side` it also refuses CPUs that are offline, SMT siblings of each other
or not performance cores, a port in use, missing locks or runtime paths, and a set
`MBX_REMOTE_URL`. `launch` runs the check locally and on the host, copies the stage under
the host's locks and queues a systemd user unit that takes `~/lanes/.bench.lock` and then
`~/lanes/.heavy.lock`, and `--dry-run` prints those commands instead. The unit's `run`
checks again under the locks, times a first pass, reruns the queries flagged in any pair
with more rounds and writes `verdict.md`. A pass cannot decide a pair when the two arms
answer a query differently, when either arm's answer check fails or when an arm has no
answer to a query, and `verdict.md` marks that pass invalid and names those queries. Every
staged query needs these answers, whether or not its requests left a timing. In a run of
several tips or clients, every arm must give the same answers, so one arm that answers
differently stops every pair of the run.

A batch that is meant to change some answers, such as the fix of a wrong result, names
those queries with `stage --expected-answer-change q1,q2` and says why with
`--expected-answer-change-reason`, which run.env holds as `EXPECTED_ANSWER_CHANGE` and
`EXPECTED_ANSWER_CHANGE_REASON`. For those queries alone, answers that differ between the
binaries no longer stop the pass, and `verdict.md` names the changed queries and the
reason. Each arm must still give one answer, arms that run the same binary must still
agree, and a failed or missing answer check still stops the pass. A listed query whose
answers stay the same is reported without stopping the pass. `preflight` refuses a list
without a reason and a name that is not a staged query.

Early stopping runs only in shadow mode. With `EARLY_STOP=shadow`, which `stage` writes by
default, `run` replays a stopping rule on the finished first pass and writes `shadow.md` and
`pass1/shadow-X-Y.json` beside the verdict, and `timing-kit.py shadow PASS_DIR` does the same
for any finished pass of the harness, such as a batch screen's. A query that is not a control
stops only once the rule has stopped on both its execution time and its wall time, since
the gates score both, and each metric's flag is then taken on the rounds that the query
keeps. For the flag at the bound, a metric stops once a 99.5% t interval of its per-round
log ratios, after at least three rounds, lies wholly below the bound with the pooled ratio
below it too, or lies at or above the bound. An interval cannot answer a rule that asks
whether every round is above 1, so `EARLY_STOP_RULES=every-round`, which `stage
--early-stop-rules` writes, gives that question the exact stop instead. A metric then stops
at its first round at or below 1, where the answer is no whatever the later rounds hold, and
otherwise runs every round, and a cost is flagged when every round is above 1 and the median
adds more than 0.5 µs. A cost in every round needs timings of both variants in every round
that the pass scheduled, including a round that left no samples at all. The schedule is
`ROUNDS` in the pass's run.env, or in its parent's when the pass has none, where a rerun takes
`RERUN_ROUNDS`. When a round lacks timings, the run.env that decides gives no count, or the
pass ran rounds past it, and no round is at or below 1, the question cannot be decided, so no
cost is flagged and the record lists the query's metric as undecidable. The
bound's pooled flag is unaffected. `EARLY_STOP_RULES=bound,every-round` answers both questions, and the
query stops at the later of the two stops. The default is `bound`. The controls run every
round and judge the host's spread and drift, while the checks of answers, missing timings
and server processes per query apply to the shadow as they do to all rounds. When their
same-binary spread is between 2.2% and the 3% bound, the stopped queries would run their
remaining rounds and the rule of all rounds would decide. The record gives each query's stop
round and, for each metric and question, its stop and flag beside the flag of all rounds. It
also gives both validities, the share of requests that would have run and a hash of the
samples, and a run agrees when every flag and the validity match. Shadow mode never
changes the verdict, the flagged queries, the rerun or the exit status. It tests the decision
rule only, since live stopping would also change which queries run between the remaining ones
and would run a fallback's remaining rounds in new server processes.

The harness forks curl, grep and awk for every request. `REQUEST_CLIENT=persistent` sends
the same requests from one process over one kept-alive connection, without those processes.
Back-to-back requests can find the server's caches and clocks warmer than requests with a
process start between them, so the persistent client may measure a different regime. No
screen uses it until an Intel host run shows that it keeps the screen's verdicts. `REQUEST_GAP_MS` adds a pause before each of its requests, and
`timing-kit.py stage --clients` times every arm under several clients in one run for that
qualification.

The busy loops that keep the timing CPUs awake are shell loops that never enter the kernel.
Under a kernel with lazy preemption, such as one that logs `Dynamic Preempt: lazy`, a server
or client that another CPU wakes waits for the next scheduler tick on a CPU that runs such a
loop. Each request's client wall time then gains up to one millisecond per wake-up, and the
wall times of a 1000 Hz kernel fall on whole milliseconds. `SPIN_LOOP=syscall`, which
`timing-kit.py stage --spin-loop syscall` writes, runs a loop of redirections to `/dev/null`
in their place, whose system calls let the woken task run within microseconds. The default
stays `SPIN_LOOP=user` until an Intel host run shows that the other loop keeps the screen's
verdicts, and runs under different loops are never compared. `env.txt` and `verdict.md`
name the loop.

### Query screens

`bench:remote` runs `scripts/bench-remote.sh`, which hands its arguments to
`scripts/nsc-bench.sh`. The script keeps its old name, and it compares the query times of
two Sparkles builds on a Boat worker, so a relative A/B comparison does not have to wait
for a quiet local machine. A and B are git revisions or paths to `sparkles` binaries. The
script builds each revision before the timed run, from a `git archive` of the revision,
either on this machine or on a build host, and caches the binary in
`~/.cache/sparkles-nsc` (`SPARKLES_NSC_CACHE`). A local build uses whatever compilers the
shell provides, so run it inside `nix develop`. The dataset comes from
`scripts/gen-data.py` and is cached there as zstd. The queries are those of
`scripts/bench.sh` except `export-500k`.

Revision builds use Boxington's shared immutable cache and a separate managed target
for each archived source tree. The build and binary copy hold one target lease, so
collection cannot remove the executable before it is staged. Revision builds accept
feature flags and `--locked`, `--offline` or `--frozen`. Configuration files, target
selectors and output overrides are refused. Supply a prebuilt binary when a comparison
needs other settings. The binary cache keys each entry by commit and by the SHA-256 of
the `--cargo-args` text, and a default build keeps the plain commit key. An entry is
reused only when its `build.txt` records the same cargo arguments, and an entry without
that record is rebuilt. Compiler changes still require removing the entry by hand.

Each build extracts its source into a private directory under
`~/.cache/sparkles-nsc/src` and removes it when the run ends. The next build of the
same entry also removes trees that killed runs left behind. A lock per cache entry
under `locks` serializes builds of the same entry, and a build that outlives a killed
run keeps the lock. A second run of the same commit and
cargo arguments waits for the first build, then reuses the finished binary. Runs of
different commits or arguments build at the same time. The script needs `flock`.

The release link of the server takes about 10 GiB in one process, which can push a busy
laptop out of memory. `--build-host` therefore moves the build to another machine over
ssh. `--build-host local` builds on this machine, a host name builds on that host, and
`auto` takes the first host listed in `SPARKLES_NSC_BUILD_HOSTS` that is reachable, whose
`~/lanes/.heavy.lock` is free, that runs no gate unit and that has 20 GiB free
(`SPARKLES_NSC_BUILD_MIN_FREE_GB`). When every such host is busy, the build waits for the
heavy lock of the first one, and the message says that `--build-host local` builds here
instead. When no listed host can be reached, the run stops. Without the option, the run
uses `auto` when `SPARKLES_NSC_BUILD_HOSTS` is set and builds locally otherwise. The
variable comes from the environment or from a `SPARKLES_NSC_BUILD_HOSTS=` line in
`~/.config/sparkles/nsc-build.env` (`SPARKLES_NSC_BUILD_CONFIG`). The benchmark host never
builds, so `auto` skips it and naming it is refused.

A remote build copies the archive of the commit, with the same placeholder `ui/build` as a
local build, to a scratch directory under `~/lanes/nsc-build` on the host. The archive
travels compressed with zstd, so the host needs `zstd` on its PATH, and a copy whose stream
is cut off fails rather than leaving a partial tree. It builds there
with `scripts/nsc-build.sh` under the host's own Boxington cache, inside a systemd user
scope named `nsc-build-<commit>-<suffix>` with the gate's memory cap and 2 GiB of swap,
while it holds the host's heavy lock. On a Boat worker the cap is 12 GiB, the job that
qualification admits, and the worker's user slice allows no swap, so the build has none. The
server's final rustc peaks just above 12 GiB at any job count, so that cap runs it out of
memory, and a dedicated screen worker whose job release admits a 13 GiB build sets
`SPARKLES_BOAT_BUILD_MEMORY_MAX=13G`. The setting takes a cap from 8G to 13G. A Boat build
runs 6 compile jobs, and `SPARKLES_BOAT_BUILD_JOBS` sets another count from 2 to 8. The host's `mbx` has to match the
`mise.toml` pin.
The binary comes back into the same cache entry after a SHA-256 check, and the scratch
directory is removed when the build ends, also after a failure or Ctrl-C, which also stops
the scope. A Boat screen whose build host is its executor keeps each binary on the worker
instead and copies back only the build records, as
[Remote executors](REMOTE-EXECUTORS.md) describes. Screen binaries are built with the release
profile unchanged, including its limited debug info (`debug = 1`), so the screens build
what the other benchmarks measure and reuse the shared cache. Building them without debug info
would make every unit a cache miss, and with the binary kept on the worker its 1 GB size no
longer costs a transfer. A binary built on another host with the same pinned toolchain is comparable,
since nothing is built for the native CPU, and the compiler check below still compares A
with B. `build.txt` and `manifest.txt` name the host that built each binary, and an entry
is reused wherever it was built.

```sh
worker=boat:bx_ID   # an admitted warm Boat worker
mise run bench:remote --executor "$worker" --build-host "$worker" main my-branch      # 1.05M triples, every query
mise run bench:remote --executor "$worker" --build-host "$worker" ba547b89 c2fe4b92 --queries "optional-count minus regex-iri"
scripts/bench-remote.sh --executor "$worker" --build-host "$worker" --people 1000000 --rounds 4 main my-branch   # 10.5M triples
```

The script runs `scripts/nsc-bench-remote.sh` on the worker in a capped workload unit,
and that script needs only bash, busybox, curl and zstd. Each binary loads its own store
from the same data. The remote script then runs four rounds of A, B, B, A (`--rounds`). Each of these runs a fresh server
process pinned to CPU 2 with `RAYON_NUM_THREADS=1`, and the client and curl are pinned
to CPU 4. A busy loop at the lowest scheduling priority runs
on both CPUs, so that their vCPUs do not halt between requests (`--no-spin` turns it
off), which reduces the variation of the timings. In each server process every query gets
3 untimed and 20 timed requests (`--warmup`, `--reps`). A timed request records the
server's execution time (`execMs` of `application/x-sparkles+json`) and curl's wall time.
Before the first timed run, each binary's sorted TSV answer to every query is checksummed.

The results go to `.artifacts/nsc-bench/<time>` (`--out`). `summary.md` has, for each
query and for both measures, the medians of A and B, the ratio B/A, the ratio within
each round and the spread of each binary between its server processes, followed by the
geometric mean of the ratios. It also reports differing answers and both load times.
`manifest.txt` records each binary's commit and SHA-256, the worker and the time of each
phase. `results/samples.tsv` has every timed request.

A query whose execution-time ratio B/A is 1.10 or more is flagged (`--flag-ratio`). On
the same worker, the script then runs the flagged queries again in 8 rounds with 40 timed
requests per query and server process (`--rerun-rounds`, `--rerun-reps`), after loading
fresh stores. `summary.md` then ends with the rerun's tables and names the queries that
stay flagged, and `rerun/` holds the rerun's own results and summary. `--no-rerun` reports
the first pass alone.

The C compiler builds mimalloc, so two binaries built with different C compilers differ
on every request, by 11 to 33 thousand instructions per request between GCC 16.2 with
Clang 21 and the development shell's GCC 15.3 with Clang 22. The script therefore reads
the compilers of each binary from its `.comment` section, which names rustc, the linker
and the C and C++ compilers of its native dependencies, and writes them to
`manifest.txt`. It refuses to compare two binaries whose compilers differ or cannot be
read, unless `--allow-mixed-compilers` is given. A revision it builds also gets a
`build.txt` beside the cached binary with the shell's `cc`, `c++` and `rustc` versions
and the cargo flags. A cache entry that a build outside the shell left behind has to be
removed before the revision is built again in the shell.

A Boat worker is a shared virtual machine. A screen there is therefore suited only to a
quick look at changes of about 10% or more. It cannot
confirm a change of a few percent, and [Choosing a host](#choosing-a-host) says where to
measure those. Queries under 0.1 ms vary widely between server processes and say little
on their own.

### Write screens

`bench:remote-writes` runs `scripts/writes-remote.sh`, which hands its arguments to
`scripts/nsc-writes.sh`. No write screen on Boat or a local host has been qualified to
replace the retired Namespace one, and item 1134 tracks it. The script stages write workloads before it starts its timed
runs. Its revision builds use `SPARKLES_NSC_CACHE/writes-v2`, separately from the
query harness. Each source commit and exact `--cargo-args` string has its own build key,
target directory and cross-process lock. The lock covers publication, verification and
compressed staging. Each staged revision binary has a `bin-<id>.build.json` recording its
source, flags, build host, original compiler information and binary hash. `--build-host`
works as for the query screens. A revision built on a build host goes through
`scripts/nsc-build.sh` and the host's Boxington cache instead of its own target
directory, so it takes feature and dependency-resolution flags only. A cache hit reuses that
original provenance. Missing or inconsistent receipts refuse reuse without deleting the
entry.

This cache identifies source and build arguments. It does not make compiler, environment
or external configuration changes hermetic, so use a new cache root for a rebuild under a
changed environment. File arguments are recorded as externally built snapshots with their
supplied path and staged hash. The launcher gives each default run a unique results
directory. `--out` requires a new destination and refuses any existing file, directory or
symlink before opening evidence files. `--index text`, `geo` or `embed` builds a
full-text, spatial or embedding index on each store after loading it, and with `embed` the
servers run with `--no-embedding`, so nothing leaves the worker. Each run's
`metrics-<run>.txt` also records the server's peak resident memory.

`--views async:N` defines N table views on each store after loading it, with
`sparkles views put`, before any server starts. Each view selects the writers' literal
predicate with its own filter, so each has a circuit of its own and every commit that
writes a literal touches all of them. Write-path items of
F13 compare `--views none` with `async:N` to measure what views add to a commit.
`commit:Q` and `graph:N` are reserved for commit-time and graph views and are refused
until the server has them.

`delay-us=4000` adds 4 ms to every synchronization and write-through write, so that a
machine whose synchronization takes a fraction of a millisecond shows the cost of a slow
device. Item 1134 calibrates the delay on the write screen's host. Measure reader tails on
forge.

`scripts/write-bench.rs` is the client of `scripts/nsc-writes.sh`. It sends each update
as one request on a kept-alive connection and requires distinct, contiguous receipts.
It sends a request again on a new connection only when writing it failed or the server
had closed the idle connection before it was sent. A request whose answer cannot be read
is an error that fails the run, because the server may have committed it. With
`--write-rate N`, the writers of the `writers` and `mixed` scenarios send N requests per
second in total, each client on its own schedule, so two variants can be compared at the
same commit rate. `--write-rate N` passes the rate to those scenarios, and
variant names must be shell identifiers.

### Other scripts

* `scripts/gen-data.py N` generates a synthetic dataset for benchmarking.
* `scripts/gen-geo.py N` generates a GeoSPARQL dataset and its queries. The data has
  points around cities, lines, polygons and an administrative hierarchy.
* `scripts/bench-geo.sh N` times the GeoSPARQL queries with and without the spatial
  index, and the nearest-neighbour query with the spatial rewrites off. It first checks
  that every run gives the same answers.
* `scripts/geosparql-benchmark.sh` runs the GeoSPARQL Compliance Benchmark. The
  benchmark is GPL-2.0, so it is never added to the repository. The script fetches it
  into `target/` at a pinned commit, and only when `SPARKLES_ALLOW_GPL_BENCHMARK=1` is
  set.
* `scripts/backup-bench.sh DB` (`mise run bench:backup DB`) backs up an existing
  database to an `fs` repository. It times a full backup, an incremental backup after
  small commits, a restore and a data verification.

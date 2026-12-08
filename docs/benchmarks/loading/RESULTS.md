---
description: Published bulk loading, compressed input, validation and compaction results for Sparkles.
---

# Loading and index builds results

This is a [manual report](../README.md#evidence-and-generated-reports). Read the
[reference setup and answer rules](../reference/README.md) with each result.

## Loading and index builds

Sparkles builds its index in one parallel pass. Parsing and vocabulary merging run on all
cores, sampled keys divide the partial vocabularies into ranges that merge in parallel,
and each 64-million-quad chunk is remapped once, sorted by SPO, OSP and PSO and written as
compressed runs. SOP, OPS and POS derive from those streams by sorting runs of the first
column, and without named graphs GSPO derives from SPO. Each permutation has its own
writer, so the input is read once.

### Bulk loading

Load times include each engine's own preparation, such as `oxigraph optimize`, and peak
RSS comes from GNU time. Each load ran once. Oxigraph reads N-Triples from standard input,
which keeps blank node labels whole and takes about three times as long as its parallel
`--file` loader.

| Load | sparkles | jena (tdb2.tdbloader) | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| 1.05M triples, time | **0.47 s** | 4.80 s | 1.36 s | 1.38 s | 4.42 s |
| 1.05M triples, peak RSS | **444 MiB** | 2,166 MiB | 629 MiB | 479 MiB | 826 MiB |
| 10.5M triples, time | **3.67 s** | 45.70 s | 9.35 s | 10.20 s | 18.22 s |
| 10.5M triples, peak RSS | 2,024 MiB | 4,433 MiB | **1,929 MiB** | 3,007 MiB | 2,184 MiB |
| SP²Bench, 10M triples, time | **3.93 s** | 44.88 s | 9.70 s | 8.90 s | 20.49 s |
| LUBM(100) closure, 24.3M triples, time | **7.57 s** | 60.38 s | 18.96 s | 20.03 s | 48.23 s |
| WatDiv, 10.97M triples, time | **3.51 s** | 33.77 s | 9.56 s | 8.92 s | 19.41 s |
| DBpedia, 1.24B lines, time | **480 s** | — | 1,674 s | 2,919 s | — |
| DBpedia, peak RSS | **6,059 MiB** | — | 11,401 MiB | 12,366 MiB | — |

*Hosts, commits and run dates for the bulk loading table appear in
[Run environment](#run-environment).*

The DBpedia load is one load of the complete input with the CPUs pinned to the
performance cores. Its peak includes file-cache pages counted in the 14 GiB scope, and
writing the numeric column during the load had no measurable cost. QLever indexed with
8 GB of sort memory and 5 million triples per batch. Jena and Oxigraph were not measured
at this scale.

### Compressed inputs

`sparkles load` read the 1.1 GB N-Triples file of the 10.5M dataset raw and compressed.
Times are medians of 3 runs, CPU is the load's user and system time, and parallelism is
CPU divided by wall time.

| Input | File size | Seconds | CPU (s) | Parallelism |
|---|---:|---:|---:|---:|
| raw | 1,121.3 MB | 3.85 | 28.5 | 7.4 |
| gzip-6 | 81.9 MB | 4.27 | 36.8 | 8.7 |
| zstd-3 | 78.6 MB | 4.08 | 36.2 | 8.7 |
| brotli-5 | 69.0 MB | 4.37 | 36.9 | 8.2 |
| lz4 | 160.0 MB | 3.99 | 36.2 | 9.0 |

Decompression runs as one stream in front of the parallel parser and adds 0.1–0.5 s.

### Jena's syntaxes

`sparkles load` reads RDF Thrift, RDF Protobuf, TriX and RDF/JSON files through their
streaming readers. A single decoder passes batches of quads to the same parallel sinks
that parse the W3C syntaxes. The previous loader rewrote each file as N-Quads in a
temporary file first and then loaded that. The table gives the wall time of the whole
command, median of 7 loads for the 1.05M file and of 5 for the 5.26M file, with the
before and after builds interleaved on one host.

| File | Before | After | Temporary disk before | Peak RSS before and after |
|---|---:|---:|---:|---:|
| RDF Thrift, 1.05M triples | 1.57 s | **1.23 s** | 105 MiB | not measured |
| RDF Protobuf, 1.05M triples | 1.33 s | **1.06 s** | 105 MiB | not measured |
| TriX, 1.05M triples | 1.70 s | **1.43 s** | 105 MiB | not measured |
| RDF/JSON, 1.05M triples | 1.81 s | **1.61 s** | 105 MiB | not measured |
| RDF Thrift, 5.26M triples | 6.50 s | **5.45 s** | 533 MiB | 1,287 and 971 MiB |
| RDF Protobuf, 5.26M triples | 6.34 s | **4.94 s** | 533 MiB | 1,276 and 999 MiB |

*The 1.05M rows come from the first version of the loader on a shared laptop, and the
5.26M rows come from the final loader on a quiet Atlas host. The after build wrote no
temporary file in any run. The load phase that `sparkles load` prints on its own is longer
than before, because the decoder now runs inside it, but the command as a whole is faster.
The decoder is a single thread, so a file that is mostly decoding gains less than one that
is mostly encoding. The final loader also sizes each quad as an N-Quads line, to bound its
batches and to hold the decoded quads to the decompressed-size cap, and that work is inside
these times. See [Run environment](#run-environment) for hosts and run records.*

### Python file objects

`Dataset.load` reads a Python file object once, as a stream, through the bulk loader
and its parallel encoders, or by a transaction when the stream ends within 8 MiB. The
previous binding inserted the quads of a file object one at a time into a transaction in
automatic mode. The table gives the median wall time and peak RSS of 5 loads into a new
database, with the two builds interleaved.

| Input | Before | After | Peak RSS before and after |
|---|---:|---:|---:|
| N-Triples file object, 5M triples | 21.07 s | **2.25 s** | 3,067 and 1,195 MiB |
| Turtle file object, 5M triples | 20.22 s | **5.86 s** | 3,066 and 581 MiB |
| N-Triples file object, 120,000 triples | 251 ms | **222 ms** | 136 and 167 MiB |
| N-Triples file object, 80,000 triples | 172 ms | 175 ms | 106 and 137 MiB |
| N-Triples file object, 20,000 triples | 51 ms | 52 ms | 64 and 69 MiB |
| N-Triples file object, one triple | **2.7 ms** | 6.4 ms | 48 and 52 MiB |
| Gzip N-Triples path, 5M triples | 1.85 s | 1.84 s | 1,232 and 1,185 MiB |

*Measured on Atlas under the host's heavy-job lock. The 5M and one-triple rows are from
the final build, and the other rows from the build before the store's check before
publication, which does not change them. An N-Triples stream is parsed in blocks of
256 MiB, at most two at a time, so a large one holds more than a load of the same file by
its path, which maps the file instead. The gzip path row covers the same block reader,
which now holds two buffers instead of up to four. A one-triple load in a new process
takes about 4 ms more than before, a fixed cost that roadmap item 445 tracks. A Turtle
stream larger than the 128 MiB read-ahead is parsed by one reader, so it gains less than
N-Triples does. See [Run environment](#run-environment) for the run records.*

### Index builds

| Build | Time | Result |
|---|---:|---|
| Full-text index, 1.05M triples | **0.39 s** (Fuseki 4.53, QLever 1.88) | 13.2 MB (QLever **11.1**, Fuseki 24.9) |
| Full-text index, 10.5M triples | **6.48 s** (Fuseki 25.98, QLever 19.35) | 122.5 MB (QLever **99.9**, Fuseki 227.8) |
| Full-text document store, every string literal of 10.5M (1,540,012 documents) | 6.17 s with zstd, 6.07 s with LZ4 | 114.1 MB with zstd (the default), 117.3 MB with LZ4 |
| HNSW vector index, 100,000 × 384 dimensions, `M=16`, `efConstruction=128` | 6.43 s | 163 MB of mapped files, 1,044.4 MB peak RSS |
| HNSW vector index, 1,000,000 × 384 dimensions, in-process example | 63.5 s. USearch 2.26.2 in half precision takes 50.0 s. | Recall@10 is 0.963 at `ef=128`. Peak RSS is 12.6 GB. |
| Spatial index, 180,640 geometries | 0.54 s | 13.8 MiB |
| RDFS materialization, 1,001,418 triples to 2,751,996 with inferences | 3.974 s, of which inference takes 2.323 s | — |
| Numeric column added to the DBpedia index by `sparkles vocab-index` | 4.8 s | 20.7 MB |
| Predicate patterns, DBpedia 50M slice, 41.1M quads | 0.36 s of a 26.0 s load | 24.1 MB, 1.6% of the index |

The half-precision graph build takes the vector index build from 14.02 s to 6.43 s at
100,000 vectors and from 139.5 s to 63.5 s at a million, and raises the peak RSS of the
million-vector build from 10.2 GB to 12.6 GB.

### Validation

| Validation of 1.05M triples, medians of 5 | Parallel | Sequential |
|---|---:|---:|
| SHACL, 20 shapes, 48,428 results | 449 ms | 933 ms |
| ShEx, 152,000 shape associations | 1.532 s | 2.192 s |

<a id="partial-compaction-and-the-spatial-index"></a>

### Compaction

Compaction writes a new generation while writes go on. A partial compaction rewrites only
the index blocks a delta touches. This test loads the 10.5M data, copies the store for each
delta and compacts once with partial compaction forced and once without. Each delta is 90%
new `foaf:knows` links and 10% deleted `foaf:age` quads between existing terms.
Concentrated deltas touch a narrow range of people, and spread deltas choose people at
random. The generation has 2,254 blocks over seven permutations.

| Delta | Blocks rewritten | Partial build | Full build |
|---|---:|---:|---:|
| 1,000 concentrated | 102 | 0.112 s | 7.343 s |
| 10,000 concentrated | 107 | 0.584 s | 7.168 s |
| 100,000 concentrated | 117 | 0.234 s | 7.317 s |
| 1,000 spread | 1,201 | 0.572 s | 7.313 s |
| 10,000 spread | 1,223 | 0.597 s | 7.245 s |
| 100,000 spread | 1,223 | 0.669 s | 7.752 s |

Partial compaction is 12–66× faster in these samples, and the writer lock is held for 3.0
to 12.1 ms. Automatic selection chooses partial compaction for every delta here.

With a spatial index, the index's base is built alongside the new generation rather than
at the switch. On 100,000 point features with 500 commits before each compaction and 100
more during its build, the median writer lock at the switch is 4.9 ms without a spatial
index, 64.5 ms when the spatial base is built at the switch, and 25.3 ms when it is built
with the generation, which is the default.

### Document conversion in a child process

The server converts each PDF and Office document in a child process with resource limits
([C18](../../specs/C18-natural-language-questions-and-ingest.md) §7.1.1). Each figure is over 200 conversions of the
5 KB DOCX fixture with the release binary, made by the ignored test
`ingest::isolate::tests::overhead`.

| 5 KB DOCX | Median | 90th percentile |
|---|---:|---:|
| In process | 41 µs | 54 µs |
| On a thread, the fallback path | 85 µs | 184 µs |
| In a child process | 8.5 ms | 9.5 ms |

*Measured on a shared 16-core development laptop, not a quiet machine.*

Starting `/bin/true` took 2 to 4 ms on the same machine, so most of the child's cost is
starting a process. The child adds about 10 ms to each document, which is small next to
the model calls of an ingestion. Each running conversion may also use up to
`--convert-memory`, 2 GiB by default, of address space beside the server.

### Tables through mappings

A YARRRML mapping of a CSV table runs faster than C05's default mapping of the same
table ([spec F19](../../specs/F19-mappings-and-virtual-graphs.md#outcome)). The table has
1,000,000 rows of four columns, and both mappings write the same 4,000,000 triples, one
subject per row and one predicate per column. The figures are medians of three rounds of
the release binary on a shared Atlas host, so these are not quiet-machine figures.

| 1,000,000 rows | Wall time | Peak memory |
|---|---:|---:|
| `sparkles csv convert`, the C05 default mapping | 2.81 s | 39 MB |
| `sparkles map run`, the YARRRML mapping | 1.61 s | 41 MB |
| `sparkles load`, the C05 default mapping | 4.12 s | 830 MB |
| `sparkles load --mapping`, the YARRRML mapping | 2.88 s | 834 MB |

C05's default mapping passes each cell through CSVW's datatype and URL template steps,
which the mapping engine does not have. A Parquet file of 10,000,000 rows
and two columns, 227 MB on disk, maps to 20,000,000 triples in 11.6 s with a peak of
46 MB, since the file is read one row group at a time.

### Bulk SPARQL LOAD

A single-operation SPARQL `LOAD` takes the bulk rebuild path once its estimated quad count
or probed decompressed stream length exceeds `bulk_threshold` ([spec X16](../../specs/X16-storage-consolidation/SPEC.md#outcome)).
The table below compares the default bulk threshold against forced transactional execution
(`bulk_threshold = u64::MAX`) when loading 1,000,000 N-Triples quads (~80 MiB) into a
1,000-quad seeded store through the ignored `sparql_load_profile` harness in release builds,
with one process per arm so `VmHWM` measures each arm cleanly.

| 1,000,000 quads | Bulk wall | Transactional wall | Bulk peak RSS | Transactional peak RSS | First busy sample (bulk HTTP) | Max reader latency (bulk) |
|---|---:|---:|---:|---:|---:|---:|
| Persistent file `LOAD` | 1.811 s | 3.009 s | 575 MiB | 1,011 MiB | — | 5 to 27 µs |
| Persistent loopback HTTP `LOAD` | 1.376 s | 2.287 s | 560 MiB | 1,014 MiB | 12.8 ms | 5 to 27 µs |
| In-memory file `LOAD` | 1.192 s | 2.090 s | 798 MiB | 1,013 MiB | — | 5 to 27 µs |
| In-memory loopback HTTP `LOAD` | 1.750 s | 2.190 s | 778 MiB | 1,016 MiB | 13.8 ms | 5 to 27 µs |

*Measured on a Boat worker through the ad-hoc `sparql_load_profile` release harness (one
process per arm; see [Run environment](#run-environment)). Boat worker timings are
approximate directional figures rather than a quiet Intel host A/B comparison, and are
recorded directly from the profile harness without a separate raw run file under `runs/`.
The lock probe polls `try_write_with(no_wait)` every 1 ms and reports the first observed
busy sample (`first_busy`), which estimates pre-lock fetch and probe time at millisecond
resolution rather than timing the writer's full hold interval. Every bulk arm left an
empty delta and kept concurrent snapshot reads lock-free.*

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Bulk loading (synthetic, SP²Bench, LUBM, WatDiv) | `forge` | Sparkles `6699f27d` (2026-10-23); peer engines 2026-10-18 to 2026-10-20 | Workload records under `docs/benchmarks/` |
| Bulk loading (DBpedia 1.24B) | `forge` (14 GiB scope, performance cores pinned) | 2026-10-03 to 2026-10-09 | [DBpedia results](../dbpedia/RESULTS.md) |
| Jena syntaxes (1.05M) | Shared laptop (Intel Core Ultra X7 358H) | First streaming loader build, 2026-10-30 | [2026-10-30-jena-syntaxes-local](runs/2026-10-30-jena-syntaxes-local/README.md) |
| Jena syntaxes (5.26M) | `atlas` (Intel Core i5-13500, 20 logical CPUs, quiet) | Final streaming loader build, 2026-10-31 | [2026-10-31-jena-syntaxes-atlas](runs/2026-10-31-jena-syntaxes-atlas/README.md) |
| Python file objects (`Dataset.load`) | `atlas` (Intel Core i5-13500, 20 logical CPUs, heavy-job lock) | Final and pre-publication builds (including earlier RDF Thrift / buffered run), 2026-10-31 | [2026-10-31-python-file-objects-atlas](runs/2026-10-31-python-file-objects-atlas/README.md) |
| Document conversion in a child process | Shared 16-core development laptop (not quiet) | Release binary, `ingest::isolate::tests::overhead` | Inline test output |
| Tables through mappings (YARRRML vs C05) | `atlas` (Intel Core i5-13500, 20 threads, shared) | Sparkles `9bd9feb6`, 2026-10-24 | Inline run output |
| Bulk SPARQL `LOAD` | Boat worker (8 vCPU, 16 GiB) | Sparkles `59862356`, release `sparql_load_profile` harness | Ad-hoc profile harness (no `runs/` file) |

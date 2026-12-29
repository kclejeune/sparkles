---
description: Published bulk loading, compressed input, validation and compaction results for Sparkles.
---

# Loading and index builds results

[Manual report](../README.md#evidence-and-generated-reports) · [Methodology](README.md) · [Reference setup](../reference/README.md)

## Loading and index builds

Loading benchmarks measure wall time, peak RAM and disk size to parse RDF files into queryable indexes, compressed inputs, secondary indexes and mapped tabular datasets. Sparkles builds all index permutations in one parallel pass over 64M-quad chunks without
re-reading input files.

### Bulk loading

Single loads including engine preparation (peak RSS from GNU time). Oxigraph reads
standard input (~3× slower than its parallel `--file` loader) to preserve blank nodes.
DBpedia ran on pinned P-cores under a 14 GiB cap (including file-cache pages), with QLever
using 8 GB sort memory and no Jena or Oxigraph runs. See [Run environment](#run-environment).

| Load | sparkles | jena (tdb2.tdbloader) | qlever | fluree | oxigraph |
|---|---:|---:|---:|---:|---:|
| 1.05M triples, time | **0.50 s** | 4.80 s | 1.36 s | 1.38 s | 4.42 s |
| 1.05M triples, peak RSS | 509 MiB | 2,166 MiB | 629 MiB | **479 MiB** | 826 MiB |
| 10.5M triples, time | **3.00 s** | 45.70 s | 9.35 s | 10.20 s | 18.22 s |
| 10.5M triples, peak RSS | 2,107 MiB | 4,433 MiB | **1,929 MiB** | 3,007 MiB | 2,184 MiB |
| SP²Bench, 10M triples, time | **3.26 s** | 44.88 s | 9.70 s | 8.90 s | 20.49 s |
| LUBM(100) closure, 24.3M triples, time | **6.10 s** | 60.38 s | 18.96 s | 20.03 s | 48.23 s |
| WatDiv, 10.97M triples, time | **2.94 s** | 33.77 s | 9.56 s | 8.92 s | 19.41 s |
| DBpedia, 1.24B lines, time | **439 s** | — | 1,674 s | 2,919 s | — |
| DBpedia, peak RSS | **5,723 MiB** | — | 11,401 MiB | 12,366 MiB | — |

### Compressed inputs

Medians of 3 `sparkles load` runs on the 10.5M N-Triples dataset (`raw`, `gzip-6` and `zstd-3` refreshed on quiet `forge` build `27b2cd3`; `brotli-5` and `lz4` retain prior `forge` baselines):

| Input | File size | Seconds | CPU (s) | Parallelism |
|---|---:|---:|---:|---:|
| raw | 1,121.3 MB | **3.00** | **16.5** | 5.5 |
| gzip-6 | 81.9 MB | 3.37 | 22.8 | 6.8 |
| zstd-3 | 78.6 MB | 3.16 | 21.5 | 6.8 |
| brotli-5 | **69.0 MB** | 4.37 | 36.9 | 8.2 |
| lz4 | 160.0 MB | 3.99 | 36.2 | **9.0** |

### Jena's syntaxes

Streaming `sparkles load` medians (7 runs on a shared laptop at 1.05M, 5 runs on quiet
Atlas at 5.26M, no temporary files):

| File | Wall time | Peak RSS |
|---|---:|---:|
| RDF Thrift, 1.05M triples | 1.23 s | not measured |
| RDF Protobuf, 1.05M triples | 1.06 s | not measured |
| TriX, 1.05M triples | 1.43 s | not measured |
| RDF/JSON, 1.05M triples | 1.61 s | not measured |
| RDF Thrift, 5.26M triples | 5.45 s | 971 MiB |
| RDF Protobuf, 5.26M triples | 4.94 s | 999 MiB |

### Python file objects

Five-load Atlas medians for `Dataset.load` (streams under 8 MiB use a transaction, larger
N-Triples/gzip streams buffer up to two 256 MiB blocks, and Turtle streams over 128 MiB
parse single-threaded):

| Input | Wall time | Peak RSS |
|---|---:|---:|
| N-Triples file object, 5M triples | 2.25 s | 1,195 MiB |
| Turtle file object, 5M triples | 5.86 s | 581 MiB |
| N-Triples file object, 120,000 triples | 222 ms | 167 MiB |
| N-Triples file object, 80,000 triples | 175 ms | 137 MiB |
| N-Triples file object, 20,000 triples | 52 ms | 69 MiB |
| N-Triples file object, one triple | 6.4 ms | 52 MiB |
| Gzip N-Triples path, 5M triples | 1.84 s | 1,185 MiB |

### Index builds

| Build | Time | Result |
|---|---:|---|
| Full-text index, 1.05M triples | **0.47 s** (Fuseki 4.53, QLever 1.88) | 12.3 MB (QLever **11.1**, Fuseki 24.9) |
| Full-text index, 10.5M triples | **5.24 s** (Fuseki 25.98, QLever 19.35) | 116.5 MB (QLever **99.9**, Fuseki 227.8) |
| Full-text document store, every string literal of 10.5M (1,540,012 documents) | 6.17 s with zstd, 6.07 s with LZ4 | 114.1 MB with zstd (the default), 117.3 MB with LZ4 |
| HNSW vector index, 100,000 × 384 dimensions, `M=16`, `efConstruction=128` | 6.38 s | 211.3 MB of mapped files, 655.0 MB peak RSS |
| HNSW vector index, 1,000,000 × 384 dimensions, in-process example | 63.5 s. USearch 2.26.2 in half precision takes 50.0 s. | Recall@10 is 0.963 at `ef=128`. Peak RSS is 12.6 GB. |
| Spatial index, 180,640 geometries | 1.21 s | 0.9 MiB in-memory geometry state, 86.3 MiB mapped files |
| RDFS materialization, 1,001,418 triples to 2,751,996 with inferences | 3.974 s, of which inference takes 2.323 s | — |
| Numeric column added to the DBpedia index by `sparkles vocab-index` | 4.8 s | 20.7 MB |
| Predicate patterns, DBpedia 50M slice, 41.1M quads | 0.36 s of a 26.0 s load | 24.1 MB, 1.6% of the index |

### Validation

| Validation of 1.05M triples, medians of 5 | Parallel | Sequential |
|---|---:|---:|
| SHACL, 20 shapes, 48,428 results | **449 ms** | 933 ms |
| ShEx, 152,000 shape associations | **1.532 s** | 2.192 s |

### Partial compaction and the spatial index

Partial compaction rewrites only touched index blocks out of 2,254 blocks on the 10.5M
store (90% new `foaf:knows`, 10% deleted `foaf:age`, 12–66× faster, writer lock 3.0–12.1 ms):

| Delta | Blocks rewritten | Partial build | Full build |
|---|---:|---:|---:|
| 1,000 concentrated | 102 | **0.112 s** | 7.343 s |
| 10,000 concentrated | 107 | **0.584 s** | 7.168 s |
| 100,000 concentrated | 117 | **0.234 s** | 7.317 s |
| 1,000 spread | 1,201 | **0.572 s** | 7.313 s |
| 10,000 spread | 1,223 | **0.597 s** | 7.245 s |
| 100,000 spread | 1,223 | **0.669 s** | 7.752 s |

On 100,000 spatial points (500 prior commits, 100 during build), median writer lock at
generation switch was 4.9 ms without a spatial index and 25.3 ms with one.

### Document conversion in a child process

Isolated PDF/Office conversion overhead over 200 runs of a 5 KB DOCX fixture on a shared
development laptop (approximate, default `--convert-memory` 2 GiB,
[spec](../../specs/C18-natural-language-questions-and-ingest.md) §7.1.1):

| 5 KB DOCX | Median | 90th percentile |
|---|---:|---:|
| In process | **41 µs** | **54 µs** |
| On a thread, the fallback path | 85 µs | 184 µs |
| In a child process | 8.5 ms | 9.5 ms |

### Tables through mappings

Shared-Atlas medians (3 rounds, approximate, 1M rows to 4M triples,
[spec](../../specs/F19-mappings-and-virtual-graphs.md#outcome)):

| 1,000,000 rows | Wall time | Peak memory |
|---|---:|---:|
| `sparkles csv convert`, the default CSV mapping | 2.81 s | **39 MB** |
| `sparkles map run`, the YARRRML mapping | **1.61 s** | 41 MB |
| `sparkles load`, the default CSV mapping | 4.12 s | **830 MB** |
| `sparkles load --mapping`, the YARRRML mapping | **2.88 s** | 834 MB |

A 10M-row, 227 MB Parquet file mapped to 20M triples in 11.6 s at 46 MB peak memory.

### Bulk SPARQL LOAD

Approximate directional Boat comparison (`sparql_load_profile`, 1M N-Triples quads into a
1,000-quad store) of default bulk rebuild against forced transactional execution
([spec](../../specs/X16-storage-consolidation/SPEC.md#outcome)). Every bulk arm left an
empty delta and lock-free snapshot reads. The 1 ms lock probe estimates pre-lock fetch/probe
time, not full writer hold duration.

| 1,000,000 quads | Bulk wall | Transactional wall | Bulk peak RSS | Transactional peak RSS | First busy sample (bulk HTTP) | Max reader latency (bulk) |
|---|---:|---:|---:|---:|---:|---:|
| Persistent file `LOAD` | **1.811 s** | 3.009 s | **575 MiB** | 1,011 MiB | — | 5 to 27 µs |
| Persistent loopback HTTP `LOAD` | **1.376 s** | 2.287 s | **560 MiB** | 1,014 MiB | 12.8 ms | 5 to 27 µs |
| In-memory file `LOAD` | **1.192 s** | 2.090 s | **798 MiB** | 1,013 MiB | — | 5 to 27 µs |
| In-memory loopback HTTP `LOAD` | **1.750 s** | 2.190 s | **778 MiB** | 1,016 MiB | 13.8 ms | 5 to 27 µs |

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Bulk loading Sparkles refresh (synthetic 1.05M and 10.5M, full-text index builds) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `eeff6c3c50d1eb31d43e346b0e168a48d8754e15` (binary SHA-256 `9dbbeaf02ff573f7585cc7a7dcc6041d8cce3b25c7bb738e75705fa7c12dca21`) | [synthetic](../synthetic/RESULTS.md), [full-text](../full-text/RESULTS.md) |
| Bulk loading and compressed inputs Sparkles `27b2cd3` refresh (SP²Bench 10M, LUBM, WatDiv, DBpedia 1.24B) | `forge` (Intel Core i5-13500, Linux `7.3.3`, quiet single-job) | Sparkles `27b2cd3aaa2c44c412de06d94f51e8ede3aa3305` (SHA-256 `891de77f9dbc8f44775d99195c8eb906120bbc143e510f9072b9091202eb8298`) | [compressed-load-10.5m-record.json](runs/2026-12-28-forge-27b2cd3/compressed-load-10.5m-record.json), [SP²Bench](../sp2bench/RESULTS.md), [DBpedia](../dbpedia/RESULTS.md) |
| Bulk loading peer baselines (synthetic, SP²Bench, LUBM, WatDiv) | `forge` | Sparkles `6699f27d` (2026-10-23); peer engines 2026-10-18 to 2026-10-20 | Workload records under `docs/benchmarks/` |
| Bulk loading peer baselines (DBpedia 1.24B) | `forge` (14 GiB scope, performance cores pinned) | 2026-10-03 to 2026-10-09 | [DBpedia results](../dbpedia/RESULTS.md) |
| Jena syntaxes (1.05M) | Shared laptop (Intel Core Ultra X7 358H) | First streaming loader build, 2026-10-30 | [2026-10-30-jena-syntaxes-local](runs/2026-10-30-jena-syntaxes-local/README.md) |
| Jena syntaxes (5.26M) | `atlas` (Intel Core i5-13500, 20 logical CPUs, quiet) | Final streaming loader build, 2026-10-31 | [2026-10-31-jena-syntaxes-atlas](runs/2026-10-31-jena-syntaxes-atlas/README.md) |
| Python file objects (`Dataset.load`) | `atlas` (Intel Core i5-13500, 20 logical CPUs, heavy-job lock) | Final and pre-publication builds (including earlier RDF Thrift / buffered run), 2026-10-31 | [2026-10-31-python-file-objects-atlas](runs/2026-10-31-python-file-objects-atlas/README.md) |
| Document conversion in a child process | Shared 16-core development laptop (not quiet) | Release binary, `ingest::isolate::tests::overhead` | Inline test output |
| Tables through mappings (YARRRML and CSV) | `atlas` (Intel Core i5-13500, 20 threads, shared) | Sparkles `9bd9feb6`, 2026-10-24 | Inline run output |
| Bulk SPARQL `LOAD` | Boat worker (8 vCPU, 16 GiB) | Sparkles `59862356`, release `sparql_load_profile` harness | Ad-hoc profile harness (no `runs/` file) |

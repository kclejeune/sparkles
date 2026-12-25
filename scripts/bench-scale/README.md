# Massive-Scale Query and Indexing Benchmark Suite

`scripts/bench-scale/` provides refetchable, idempotent benchmark harnesses for head-to-head
Sparkles and QLever comparisons (with optional Apache Jena Fuseki, Oxigraph, and Virtuoso
reference hooks) across six massive-scale RDF workloads.

Every harness implements the same lifecycle subcommands (`fetch`, `run`, `verify`, `clean`,
and `all`), records SHA-256 checksums in `checksums.sha256`, supports `--dry-run`,
`--keep-data`, and `--clean-after`, checks answers via `scripts/bench-answers.py`, and writes
validated Record v3 records (`results/record.json`, content-addressed
`results/runs/sha256-<digest>/record.json`, and `results/RUNS.json`).

## Harnesses

| Suite | Script | Scales / Aliases | Workload Focus |
|---|---|---|---|
| Wikidata Truthy + WDBench | `scripts/bench-scale/wdbench.py` | `--slice smoke\|10m\|100m\|1b\|full` | Streaming Wikidata Truthy slices and 2,658 official WDBench queries (`single_bgps`, `multiple_bgps`, `opts`, `paths`, `c2rpqs`, `navigational`). |
| LDBC SNB RDF | `scripts/bench-scale/ldbc_snb.py` | `--sf 1\|10\|100\|300` | Official Cloudflare R2 `composite-merged-fk` archives streamed from CSV to canonical `sn:` / `snvoc:` N-Triples, 21 Interactive queries, and 10 BI analytical queries. |
| UniProt RDF | `scripts/bench-scale/uniprot.py` | `--scale smoke\|swissprot\|swissprot+trembl-100m\|swissprot+trembl-1b` | Official UniProt `RELEASE.meta4` metalink shards converted to named-graph N-Quads (`.nq.zst`) with SIB UniProt SPARQL examples and 12 core quad, `UNION`, `FILTER`, and `REGEX` queries. |
| OpenStreetMap RDF GeoSPARQL | `scripts/bench-scale/osm_rdf.py` | `--region liechtenstein\|luxembourg\|switzerland\|baden-wuerttemberg\|germany\|europe\|prebuilt-planet` | Geofabrik PBF extracts converted with `osm2rdf` (native or Podman/Docker) or QLever's prebuilt planet dump, Sparkles `index geo build`, and 14 GeoSPARQL spatial-join and BGP queries. |
| YAGO 4.5 + RDF-star | `scripts/bench-scale/yago45.py` | `--scale tiny\|full` (`--query-mode base\|rdf12\|both`) | YAGO 4.5 releases normalized to standard N-Triples and W3C RDF 1.2 triple-term reifications (`_:r rdf:reifies <<( s p o )>>`), with 8 base KG queries and 8 SPARQL 1.2 qualifier queries. |
| Classic Scaling Curves | `scripts/bench-scale/scale_classic.py` | `--suite watdiv\|sp2b\|bsbm-explore\|bsbm-bi\|all`, `--scales 10m,100m,1b` | Parameterized wrapper around `scripts/bench-watdiv.sh`, `scripts/bench-sp2b.sh`, and `scripts/bench-bsbm.sh` that cleans between scale points and aggregates `scaling-curve.md`. |

## Common Usage

Preview any harness without downloading data or starting servers:

```sh
python3 scripts/bench-scale/wdbench.py all --slice 100m --engine sparkles,qlever --dry-run
python3 scripts/bench-scale/ldbc_snb.py all --sf 10 --engine sparkles,qlever --dry-run
python3 scripts/bench-scale/uniprot.py all --scale swissprot --engine sparkles,qlever --dry-run
python3 scripts/bench-scale/osm_rdf.py all --region switzerland --engine sparkles,qlever --dry-run
python3 scripts/bench-scale/yago45.py all --scale full --query-mode base --engine sparkles,qlever --dry-run
python3 scripts/bench-scale/scale_classic.py all --suite all --scales 10m,100m --engine sparkles,qlever --dry-run
```

`ldbc_snb.py --max-rows-per-table N` caps each table over all of its part files. The cap is
recorded beside the converted file and in the run's data parameters. `fetch` and `all`
convert again when it differs, and `run` stops.

Verify every upstream URL with lightweight HTTP HEAD requests:

```sh
python3 scripts/bench-scale/bench_scale.py check-urls
```

Run the sequential Tier-1 schedule on a quiet benchmark host with 12 GiB memory isolation and
automatic cleanup of raw downloads and indexes after each verified record:

```sh
python3 scripts/bench-scale/bench_scale.py sequential --profile tier1 --engine sparkles,qlever --server-mem-max 12G --client-cpu 11
```

BSBM tools v0.2 are licensed under GPL-3.0. In `scale_classic.py` and the Tier-1 sequential
schedule, `bsbm-explore` and `bsbm-bi` are skipped with a notice unless
`SPARKLES_ALLOW_GPL_BENCHMARK=1` is set in the environment. Set `SPARKLES_ALLOW_GPL_BENCHMARK=1`
to include BSBM alongside WatDiv and SP2Bench.

## 1B-10B+ Stress-Test Suite

The `scale_*.py` harnesses and `run-all-scale.sh` test Sparkles and peer engines under strict
memory caps using only the Python 3.10+ standard library. Generators stream deterministic data
directly into loaders without writing multi-hundred-gigabyte intermediate files unless an
explicit file option is passed.

Each suite accepts `--scale smoke|100m|1b|10b`, `--memory-cap-gb 28`, `--out <dir>`,
`--binary <path>`, `--comparators <list>`, `--no-systemd`, `--allow-uncapped`, `--keep-data`,
and `--dry-run`. Sparkles runs with its built-in durable group-commit WAL, which is recorded
in `record.json`. When `--memory-cap-gb` is greater than zero and `systemd-run --user --scope`
is unavailable, the harnesses refuse to run unless `--allow-uncapped` or `--no-systemd` is
passed. Every run writes immutable `manifest.txt`, `record.json` (schema
`sparkles-bench-scale-v1`), and raw logs under `logs/`. Existing directories containing
`record.json` are not overwritten unless `--allow-overwrite` is passed. Unavailable
comparators are recorded with status `unavailable`, and memory exhaustion, timeouts, partial
failures, or verification mismatches exit non-zero and are recorded in `record.json`.

| Suite | Script | Target Scale | Comparators (Implemented vs External Hook) |
|---|---|---|---|
| Shared utilities | `scripts/bench-scale/scale_common.py` | Host/NVMe probe, `systemd-run` caps, `VmHWM`/disk sampler, RNG, HTTP SPARQL, record writer | Not applicable |
| Core SPARQL | `scripts/bench-scale/scale_core.py` | 100M to 10B+ LUBM/WatDiv-shaped triples, load, cold-open, warm/cold queries | Implemented: `sparkles`, `oxigraph`, `qlever`, `jena`, `fluree` (file-based peers require `--data-file` or `--materialize-data`) |
| Full-Text and Entity | `scripts/bench-scale/scale_text.py` | 100M to 1B+ multilingual literals, `text:query` BM25, `text:entity` prefix/fuzzy | Implemented: `sparkles`, `qlever`, `jena` (peers require `--input`) |
| Vector and GraphRAG | `scripts/bench-scale/scale_graphrag.py` | 10M to 100M 768-dim vectors + KG, HNSW recall@10, QPS, hybrid GraphRAG | Implemented: `sparkles`, `qdrant` (requires `--qdrant-url`). Hook-only: `faiss`, `qlever` |
| GeoSPARQL | `scripts/bench-scale/scale_geo.py` | 100M to 1B+ WKT points and multi-ring polygons, PIP, `sfTouches`, `sfIntersects`, kNN | Implemented: `sparkles`, `qlever` (requires `--input`), `postgis` (requires `--postgis-dsn` and preloaded tables) |
| Graph Algorithms | `scripts/bench-scale/scale_graph.py` | 100M to 1B+ RMAT edges, `pageRank`, `wcc`, `scc`, `sssp`, `bfs`, `labelPropagation`, `clustering`, `triangleCount`, `fastRP`, k-shortest | Implemented: `sparkles`, `gapbs` (PageRank only, requires `--edges`). Hook-only: `neo4j-gds`, `kuzu` |
| Reasoning | `scripts/bench-scale/scale_reasoning.py` | 100M to 1B+ LUBM-shaped ABox, `--storage layer` refresh, `?reasoning=demand`, optional DL tail probe | Implemented: `sparkles`, `nemo` (`--dl-ontology`), `konclude` (`--dl-ontology`). Hook-only: `elk`, `hermit` |
| Incremental Views | `scripts/bench-scale/scale_incremental.py` | 100 active views across five families with `--rdfs` and SHACL guards under write bursts | Implemented: `sparkles`. Hook-only: `feldera`, `oxigraph`, `jena` |
| High Concurrency | `scripts/bench-scale/scale_concurrency.py` | 100 to 1,000 clients mixing reads, durable writes, and adversarial queries (`0` OOMs, `503` counts) | Implemented: `sparkles`, opt-in `graphdb` (`standard`/`enterprise` only; skipped with `free_edition_2_query_cap` on `free`). Hook-only: `qlever`, `jena`, `oxigraph`, `fluree` |

## Honest-Comparison and Peer-Strength Suite

Nine additional harnesses share `scale_common.py`, accept `--scale smoke|10m|100m|1b`, and
measure workloads where competing engines have dedicated strengths. Run them with
`scripts/bench-scale/run-all-scale.sh --suite honest --scale smoke` or all suites together
with `--suite all`.

| Suite | Script | Workload Focus | Comparators (Implemented vs Hook-Only) |
|---|---|---|---|
| WDBench, WCOJ, RPQ | `scripts/bench-scale/scale_wdbench.py` | Wikidata-shaped BGPs, `OPTIONAL`, `LANG`/`REGEX`, `COUNT(DISTINCT)`, triangles, 4-cliques, diamonds, `*`/`+`/`?` paths | Implemented: `sparkles`, `qlever`, `oxigraph`, `jena`, opt-in `graphdb`. Hook-only: `millenniumdb`, `virtuoso` |
| Write Churn | `scripts/bench-scale/scale_write_churn.py` | Sustained 1-triple and 10-triple 50/50 insert/delete commits, write amplification, async compaction tracking, exact count check | Implemented: `sparkles`, `oxigraph`, opt-in `graphdb`. Hook-only: `jena` |
| Time-Travel and ACL | `scripts/bench-scale/scale_timetravel_acl.py` | Deep commit history (`?at=commit:N`), `diff`/`history`, bytes/commit, `[[protections]]` masking at 0%, 50%, and 99% | Implemented: `sparkles`. Hook-only: `fluree` |
| Multi-Tenant and Graphs | `scripts/bench-scale/scale_multitenant.py` | Persistent dataset density (RSS/dataset, open FDs, cold reopen) and high named-graph cardinality with GSP churn | Implemented: `sparkles`. Hook-only: `jena`, opt-in `graphdb` |
| Result Streaming | `scripts/bench-scale/scale_streaming.py` | Chunked HTTP TSV and JSON streaming (O(1) client RAM), first-byte TTFB, rows/sec, MiB/sec, server/client RSS | Implemented: `sparkles`, opt-in `graphdb`. Hook-only: `qlever`, `virtuoso` |
| SHACL and ShEx | `scripts/bench-scale/scale_shacl_shex.py` | Recursive shapes, `sh:zeroOrMorePath`, `sh:alternativePath`, `sh:not`, `sh:qualifiedValueShape`, `sh:sparql`, full and targeted | Implemented: `sparkles`. Hook-only: `jena-shacl`, `pyshacl`, opt-in `graphdb` |
| Recovery RTO and Backup | `scripts/bench-scale/scale_recovery_rto.py` | Cold-cache reopen, mid-burst `SIGKILL` WAL replay RTO, backup `create`/`verify`/`restore` throughput | Implemented: `sparkles`. Hook-only: `jena`, `oxigraph`, `virtuoso` |
| RDF 1.2 / RDF-star | `scripts/bench-scale/scale_rdfstar.py` | Triple-term reifications (`rdf:reifies <<( s p o )>>`), qualifiers, provenance aggregations, base+annotation joins | Implemented: `sparkles`, `oxigraph`, opt-in `graphdb`. Hook-only: `jena` |
| Bulk Update and Federation | `scripts/bench-scale/scale_update_federation.py` | Single-transaction `DELETE/INSERT WHERE`, loopback `SERVICE`, `VALUES` pushdown, `SERVICE SILENT` | Implemented: `sparkles`. Hook-only: `jena`, `oxigraph`, `virtuoso`, opt-in `graphdb` |

## Opt-In GraphDB Comparator

GraphDB is never enabled by default and is excluded from `--comparators all`. Passing
`graphdb` explicitly in `--comparators` enables `--graphdb-edition free|standard|enterprise`
(default `free`), `--graphdb-url`, `--graphdb-repo`, `--graphdb-license` (or
`GRAPHDB_LICENSE_FILE`), and `--graphdb-allow-wipe`. Destructive `DELETE /statements` calls
refuse to run unless `--graphdb-allow-wipe` is passed explicitly, and non-2xx responses fail
the run. Uploads stream in bounded batches instead of buffering entire datasets in memory.
When `--graphdb-edition free` is selected, paired Sparkles runs are pinned to one CPU core via
`taskset -c 0` (recorded as `core_pin: "0"` in `record.json`), and `scale_concurrency.py`
skips `graphdb` with reason `free_edition_2_query_cap`. When `standard` or `enterprise` is
selected, Sparkles and GraphDB both run uncapped across multiple cores.

GraphDB comparisons are for private local evaluation only. Results involving GraphDB must not
be published in `docs/BENCHMARKS.md` or other public materials without written consent from
Ontotext/Graphwise.

### Running on `stanley` (32 GiB RAM / 2 TB NVMe)

Run the suite inside a `28G` systemd user scope with swap disabled, leaving headroom for the
OS and page cache:

```sh
scripts/bench-scale/run-all-scale.sh \
  --scale 1b \
  --memory-cap-gb 28 \
  --binary target/release/sparkles \
  --out .artifacts/bench-scale-10b/stanley-1b
```

Verify all harnesses locally with no Rust build or external tools:

```sh
scripts/bench-scale/run-all-scale.sh --scale smoke --dry-run --out .artifacts/bench-scale-10b/smoke-dry
```

### Comparator Setup

Peer tools are discovered from `PATH` or environment overrides (`QINDEX`, `QSERVER`,
`TDBLOADER`, `FUSEKI`, `OXIGRAPH`, `FLUREE`, `QDRANT_URL`, `POSTGIS_DSN`, `GAPBS_DIR`, `NMO`,
`KONCLUDE`, `ELK_JAR`, `HERMIT_JAR`, `FELDERA_URL`). File-based loaders in `scale_core.py`,
`scale_text.py`, and `scale_geo.py` accept `--data-file` or `--input` on NVMe when comparing
against engines that cannot ingest an anonymous stdin stream.

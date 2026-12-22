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

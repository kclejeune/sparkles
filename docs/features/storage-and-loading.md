---
description: Bulk loading RDF and tabular sources, RML and CSVW mappings, online compaction, storage quotas, local clones, dumps, and integrity checks.
---

# Storage, loading, and mappings

Sparkles stores RDF quads in immutable, compressed base generations beneath a write-ahead log (WAL) overlay. Readers run lock-free against consistent snapshots while writes acknowledge only after durability sync and group commit.

One process holds `sparkles.lock` across a dataset directory and all of its branches. While `sparkles serve` owns a directory, send uploads, compaction requests, and quota updates over HTTP instead of opening the same path from another process.

![Write path and background compaction](../images/storage-write-path.svg)

## Bulk loading

Load Turtle, TriG, N-Triples, N-Quads, RDF/XML, or JSON-LD files directly into a new or existing local dataset, including gzip, zstd, xz, and Brotli archives:

```sh
sparkles load --create --store ./catalog dataset.nq.zst
```

Sparkles inspects input size and active write guards to route small writes through the transactional delta and large imports through a parallel bulk generation build. Bulk builds verify temporary runs and quad counts before atomically swapping `CURRENT`, leaving the previous head untouched if loading fails.

RDF/XML documents of 4 MiB or more, including compressed files and documents with `rdf:ID`, are parsed in pieces on several threads. The [API reference](../API.md#compression) covers memory use and the exceptions.

On an Intel Core i5-13500 workstation (12 GiB memory cap), `sparkles load` ingests 10.5M synthetic triples in 3.00 s versus 9.35 s for QLever. Under a 14 GiB cap on pinned P-cores, it loads 1.24B DBpedia lines in 439 s at 5,723 MiB peak RSS versus 1,674 s for QLever ([loading results](../benchmarks/loading/RESULTS.md#bulk-loading)).

### Uploads to a server

On a running server, stream files into a dataset through the upload or Graph Store routes:

```http
POST /{dataset}/upload
PUT  /{dataset}/data?graph={iri}
POST /{dataset}/data?default
```

New persistent datasets default to the `partitioned` index layout (Format 6) with virtual GSPO on default-graph datasets, while `flat` (Format 5) remains selectable and Unix-only `lsm` (Format 7) is opt-in. The [storage engine reference](../reference/architecture/storage-engine.md) covers index codecs, predicate patterns, cache prewarming, and optional S3 segment tiering.

### Vocabularies and datasets from registries

The resource catalog browses [source registries](../API.md#source-registries) and loads what they list. The OBO Foundry, the Bioregistry, LOV, the DBpedia Databus, QLever datasets, Zenodo, Dataverse, the EBI Ontology Lookup Service, four OntoPortal installations and the Hugging Face Hub are built in.

The bundled registry `core` lists pinned W3C and core vocabularies and can be browsed without a network. Every other registry can be read from a mirror or disabled.

```sh
sparkles catalog harvest core --query provenance --data-dir data
sparkles catalog harvest obo-foundry --query gene --url http://localhost:3030
```

Loads accept only files with a pinned SHA-256 digest. The Databus and the Hugging Face Hub publish digests, and most ontology registries do not. A person can [pin such a file on first use](../API.md#trust-on-first-use), and scheduled or automated loads never do.

An [offline server](../USAGE.md#offline-mode) keeps loading the files that its source store holds. It refuses a file that the store lacks.

## Tabular and RML mappings

Import tabular files and structured documents without writing custom ETL scripts. Sparkles supports CSV and TSV (default keys, W3C CSVW metadata, and Tarql) alongside R2RML, RML-Core, and YARRRML mappings over CSV, JSON, Parquet, and SQLite inputs.

RML and YARRRML function maps construct directional literals with `urn:x-sparkles:fn:STRLANGDIR`, taking the text, language tag, and direction (`ltr` or `rtl`).

In the same namespace, `LANGDIR` returns the direction or an empty string for a literal without one, while `hasLANG` and `hasLANGDIR` test for a language tag and a direction.

Preview an offline mapping before writing quads, or execute a stored mapping on a running server:

```sh
sparkles graph mapping apply org-import --store ./catalog --dry-run
```

```http
PUT  /api/v1/datasets/{dataset}/mappings/{name}
POST /api/v1/datasets/{dataset}/mappings/{name}/run
```

Stored mappings are versioned, shared across branches, and editable in `/ui/workbench/mappings` with dry-run previews and cancellable task tracking for large runs. JSON mappings preserve exact numeric lexical forms.

## Compaction, quotas, and integrity

Background compaction merges WAL deltas into a new generation while reads and writes continue, swapping `CURRENT` atomically once built. Datasets on a running server compact automatically based on delta size, deletions, WAL age, and idle thresholds, deferring to active loads and backups.

Run compaction, inspect or adjust storage quotas, export compressed N-Quads, clone a snapshot, or verify an offline dataset directory from the terminal:

```sh
sparkles dataset compact --store ./catalog
sparkles config set quota --store ./catalog --max-mb 4096
sparkles dump --store ./catalog --output catalog.nq.zst
sparkles dataset verify --store ./catalog
```

On a running server, trigger compaction, manage quotas, or clone datasets through the native API routes:

```http
POST /api/v1/datasets/{dataset}/compact
PUT  /api/v1/datasets/{dataset}/settings/quota
POST /api/v1/datasets/{dataset}/clone
```

Storage quotas are enforced before commit, counting live WAL, delta vocabulary, annotation, change-log, and sealed-index bytes across a dataset and all branches. Offline verification (`sparkles dataset verify`) checks index checksums, vocabulary consistency, WAL framing, and derived indexes read-only on one directory (`--store`) or a full server data root (`--data-dir`).

## Tradeoffs and limits

- **Encryption at rest:** Sparkles encrypts temporary query spill files, backup repositories (with independent recovery keys), and sealed runtime model secrets. Live indexes, vocabulary files, and the WAL remain unencrypted on disk, so rely on host volume encryption for the data directory.
- **Filesystem requirements:** NFS and read-only mounts are unsupported for writable datasets. On open, Sparkles trims torn WAL tails and refuses directories with mid-log corruption or a missing `CURRENT` pointer.
- **Segment tiering:** moving cold `partitioned` ranges to an S3 bucket requires a versioned bucket and keeps vocabulary, SPO, statistics, and WAL local. Offline CLI commands cannot open a dataset that has cold remote ranges.
- **Format choice:** changing the vocabulary codec between front-coded and FSST requires a full compaction, and `partitioned` datasets hold the writer lock during bulk loads into already populated stores.

## Reference

- **CLI flags and options:** [CLI reference](../reference/cli.md) documents the bulk load, mapping, compaction, quota, dump, clone, and check subcommands.
- **HTTP endpoints:** [HTTP and protocol API](../reference/http-api.md) documents upload, mapping, compaction, quota, and tiering routes.
- **Engine internals and limits:** [Storage engine](../reference/architecture/storage-engine.md) explains Format 5, 6, and 7 layouts and load-planner thresholds; [Limits and tradeoffs](../reference/limits.md) lists remaining storage caps.

---
description: Migrate datasets, query extensions, and embedded code from QLever or Oxigraph to Sparkles.
---

# QLever and Oxigraph

QLever, Oxigraph, and Sparkles share open-source RDF foundations while targeting different operating envelopes. QLever focuses on multi-billion-triple analytical read endpoints, Oxigraph prioritizes a compact embedded footprint and browser WebAssembly, and Sparkles combines columnar permutation indexes with synchronized WAL updates, versioned branches, OWL 2 reasoning, and SHACL validation. See [Engine comparison](../../COMPARISON.md) and [Benchmarks](../../BENCHMARKS.md) for measured peer comparisons.

## Moving from QLever

QLever binary index files do not open in Sparkles. Reload the original N-Triples, N-Quads, or Turtle source files offline and verify the resulting database before starting the server:

```sh
sparkles load --create --loc ./db dataset.nq.gz
sparkles check --loc ./db
sparkles serve --loc catalog=./db
```

Compare numeric literal counts and spelling right after loading. QLever folds distinct lexical forms of equal floating-point values, whereas Sparkles preserves RDF 1.1 lexical identity and inlines canonical numeric forms only.

Size the block cache and query memory budgets for concurrent readers. On 10.5M triples, a 256 MiB block cache matches the 1 GiB default within 1% while lowering resident memory ([Memory and disk](../../benchmarks/memory/RESULTS.md)). See [Configuration and sizing](../../deploy/configure.md#sizing-and-scale) for host sizing guidance.

## QLever extension translation

Replace QLever-specific predicates and service calls with Sparkles equivalents before cutting over saved queries:

| QLever extension | Sparkles equivalent | Migration note |
|---|---|---|
| `ql:has-predicate` | Predicate patterns | Supported for distinct subjects; full triple counts run standard index scans. |
| `ql:contains-word` | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Enable the dataset full-text index and configure target predicates and analyzers. |
| `SERVICE spatialSearch:` | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Configure a GeoSPARQL spatial index and verify CRS coordinate order. |
| Path edge walks | [Paths and graph algorithms](../../features/paths-and-graph-algorithms.md) | Use `SERVICE path:search` for shortest or weighted edge sequences. |
| Materialized result pins | [Incremental views and live queries](../../features/incremental-views.md) | Maintain live Z-set views or pin named snapshots in [Versions and branches](../../features/versions-and-branches.md). |

## Moving from Oxigraph

Confirm first that the application does not run its store inside a web browser. Sparkles shares Oxigraph's `oxrdf`, `spargebra`, and `sparesults` parsing crates on native targets, while browser-side WebAssembly stores stay on Oxigraph.

RocksDB directories and checkpoints do not open in Sparkles. Dump each persistent Oxigraph store to N-Quads and bulk-load into a fresh Sparkles directory:

```sh
oxigraph dump --location ./oxi-db --file export.nq --format nq
sparkles load --create --loc ./sparkles-db export.nq
sparkles check --loc ./sparkles-db
```

Map embedded calls to the matching [Sparkles library](../../reference/libraries/README.md):

- **Rust:** replace `oxigraph::store::Store` with `sparkles::Dataset` ([Rust library](../../reference/libraries/rust.md)).
- **Python:** replace `pyoxigraph` with `sparkles`, `sparkles.aio`, or the `rdflib` store plugin ([Python library](../../reference/libraries/python.md)).
- **Node.js:** replace Oxigraph JS with `@sparkles-rdf/engine`, a native Node-API addon ([Node.js library](../../reference/libraries/node.md)).

Account for durability and call granularity during testing. Oxigraph's default RocksDB configuration writes without fsyncing its WAL, making serial single-triple commits fast while stalling concurrent readers. Sparkles synchronizes persistent commits by default with group commit and keeps snapshot readers unblocked beside a writer. For loops executing millions of microsecond point lookups in Python or Node.js, batch lookups into SPARQL queries or measure against [Language bindings](../../benchmarks/bindings/RESULTS.md).

## Rollback and cutover checks

1. Compare total and per-graph triple counts between the source store and Sparkles.
2. Diff SPARQL JSON result bags on representative queries for both term spelling and numeric equality.
3. Rebuild any full-text, vector, or GeoSPARQL spatial indexes required by translated queries.
4. Measure resident memory and tail latency under expected reader concurrency before retiring the source instance.

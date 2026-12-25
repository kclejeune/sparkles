---
description: Compare Sparkles with QLever and Oxigraph and migrate datasets, queries and embedded code.
---

# QLever and Oxigraph

QLever, Oxigraph and Sparkles are open-source RDF engines built around different storage and
execution tradeoffs. Compare answer parity, memory caps, durability guarantees and runtime
targets before migrating. Published timings against QLever 0.5.48 and Oxigraph 0.5.11 appear
in [Benchmarks](../BENCHMARKS.md).

## Architectural comparison

- **QLever versus Sparkles:** both store sorted columnar index permutations. QLever targets
  massive analytical read endpoints (billions to tens of billions of triples) with lower peak
  resident memory under 16 concurrent readers at 10.5M triples, aggressive numeric IRI
  compression and named result pins. Sparkles adds synchronized WAL updates, online
  compaction, versioned branches, OWL 2 reasoning, SHACL and ShEx validation and a browser
  workbench ([Sparkles versus QLever](../COMPARISON.md#vs-qlever)).
- **Oxigraph versus Sparkles:** Sparkles uses Oxigraph's `oxrdf`, `spargebra` and `sparesults`
  crates for RDF terms and parsing while replacing RocksDB with a columnar engine, cost-based
  planner and streaming executor. Oxigraph keeps a smaller embedded footprint, wins tiny
  single-call lookups in Python and Node.js and runs inside browsers via WebAssembly. Sparkles
  synchronizes persistent commits by default, keeps concurrent snapshot readers unblocked
  beside a writer and adds reasoning, search and versioning
  ([Sparkles versus Oxigraph](../COMPARISON.md#vs-oxigraph)).

## Moving from QLever

1. Reload the original N-Triples, N-Quads or Turtle source files into Sparkles. QLever index
   files cannot be opened directly.

   ```sh
   sparkles load --create --loc ./db dataset.nq.gz
   ```

2. Verify numeric literal counts and spelling. QLever folds distinct lexical forms of equal
   floating-point values (for example on full DBpedia), whereas Sparkles preserves RDF 1.1
   lexical identity and only inlines canonical numeric forms.
3. Translate QLever-specific query extensions to Sparkles equivalents:
   - **`ql:has-predicate`:** supported through predicate patterns for distinct subjects; full
     triple counts use standard scans.
   - **`ql:contains-word`:** rewrite with [full-text search](../search/README.md#full-text-search)
     and configure the target predicates and analyzer.
   - **`SERVICE spatialSearch:`:** configure a per-dataset
     [GeoSPARQL spatial index](../search/README.md#geosparql) and check CRS axis order.
   - **Path edges and pinned results:** use [path search](../search/README.md#path-search)
     for shortest or weighted edge walks and
     [incremental views](../querying/incremental-views.md) or snapshot pins where QLever used
     materialized result pins.
4. Size the block cache for the working set. On 10.5M triples, a 256 MiB cache matches the
   1 GiB default within 1% while lowering resident memory
   ([memory results](../benchmarks/memory/RESULTS.md#memory-and-the-speed-it-buys)).

## Moving from Oxigraph

1. Confirm that the application does not run its store inside a web browser. Browser-side
   WebAssembly stores stay on Oxigraph.
2. Export each persistent Oxigraph store as N-Quads. RocksDB directories and checkpoints do
   not open in Sparkles.

   ```sh
   oxigraph dump --location ./oxi-db --file export.nq --format nq
   sparkles load --create --loc ./sparkles-db export.nq
   ```

3. Map embedded calls to the matching [Sparkles binding](../reference/bindings.md): Rust
   (`sparkles`), Python (`sparkles`, `sparkles.aio` or the `rdflib` store plugin) or Node.js
   (`@sparkles-rdf/engine`, compiled as a native addon from source).
4. Account for write durability and per-call overhead. Oxigraph's default RocksDB setup writes
   without fsyncing the WAL, giving faster serial single-triple commits while stalling
   concurrent readers; Sparkles synchronizes commits by default and uses group commit across
   concurrent writers ([known tradeoffs](../BENCHMARKS.md#known-tradeoffs)). For tight loops
   making millions of microsecond point lookups in Python or Node.js, batch into SPARQL
   queries or measure against `pyoxigraph` and Oxigraph JS first.

## Verification

Check total and per-graph triple counts, compare SPARQL JSON result bags on representative
queries and verify resident memory under your expected reader concurrency before retiring the
source server.

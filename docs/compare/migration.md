---
description: Plan a move to Sparkles from Fuseki, QLever, Oxigraph, Blazegraph, GraphDB, Stardog, Fluree or a property graph.
---

# Migration to Sparkles

A migration moves data, queries, reasoning or validation rules and server policy, and each
layer transfers at a different cost. Load a copy into a fresh Sparkles store and verify answers
before switching production traffic.

## Cutover workflow

Which stages stay identical across source engines, and where do vendor features diverge?

```mermaid
flowchart TD
  S["Source store or tables"] --> E["Export N-Quads or CSV/Parquet"]
  E --> L["Bulk load into fresh Sparkles store"]
  L --> C["Configure rules, shapes and grants"]
  C --> V["Verify counts, answers and restore"]
  V --> X["Switch clients, keep source for rollback"]
```

Export each RDF dataset as N-Quads to preserve default and named graphs, then load in one pass:

```sh
sparkles load --create --loc ./db export.nq.gz
```

Compressed N-Quads, N-Triples, Turtle, TriG, RDF/XML, JSON-LD, RDF Thrift and RDF Protobuf all
load natively ([loading data](../storage/README.md#loading-data)). Inference rules, access
control and vendor extensions stay outside the dump, so configure
[reasoning](../reasoning/README.md#choosing-a-reasoning-mode),
[validation](../reasoning/validation.md) and
[access control](../server/README.md#access-control-and-security) before testing queries.

## Guides by source system

- **Apache Jena and Fuseki:** convert assembler and Shiro files, dump TDB2 stores and adopt
  HTTP clients or the JVM binding ([Fuseki and Jena guide](fuseki-and-jena.md)).
- **QLever and Oxigraph:** reload source RDF, check numeric lexical identity, translate `ql:`
  predicates and compare durability and embedded runtimes
  ([QLever and Oxigraph guide](qlever-and-oxigraph.md)).
- **Blazegraph and Ontotext GraphDB:** strip query hints, replace `bds:search`, GAS programs
  and Elasticsearch connectors and plan around single-writer replication
  ([Blazegraph and GraphDB guide](blazegraph-and-graphdb.md)).
- **Stardog:** replace live virtual SQL graphs with mapped loads, translate ICV constraints to
  SHACL and port stored queries ([Stardog guide](stardog.md)).
- **Property graphs and Neo4j:** map nodes, labels and edge properties to RDF classes,
  predicates and claim nodes or RDF 1.2 triple terms and translate Cypher to SPARQL
  ([property graphs and Neo4j guide](property-graphs.md)).
- **Fluree:** export RDF data, review unsigned commits and single-writer boundaries in
  [Sparkles versus Fluree](../COMPARISON.md#vs-fluree) and rewrite JSON-LD queries in SPARQL.

## Cutover verification

1. Compare default and named graph counts between the source store and Sparkles.
2. Diff SPARQL JSON result bags on representative queries for both term identity and numeric
   equality.
3. Enforce [SHACL or ShEx shapes](../reasoning/validation.md) and test caller permissions under
   real roles.
4. Run a backup and [test a restore](../operations/README.md#test-a-restore) on the target host.
5. Use [Benchmarks](../BENCHMARKS.md) and [known tradeoffs](../BENCHMARKS.md#known-tradeoffs)
   to set latency, cache and memory targets for load testing.

---
description: Plan a migration to Sparkles from Fuseki, QLever, Oxigraph, Blazegraph, GraphDB, Stardog, Fluree, or a property graph.
---

# Migration to Sparkles

Migrating a graph database transfers four layers at different costs: asserted RDF data, query workloads, reasoning or validation rules, and server policy. Build a parallel Sparkles store from an export, verify answers and recovery drills against the live system, and cut over traffic only after every check matches.

## Shared cutover workflow

Exporting to standard RDF or tabular formats decouples data transfer from vendor storage layouts, while server policy and vendor extensions are configured cleanly on the new instance.

1. Export the source store or relational tables to N-Quads, CSV, or Parquet.
2. Bulk load the export offline into a fresh Sparkles store.
3. Configure reasoning rules, SHACL or ShEx shapes, search indexes, and access grants.
4. Verify graph counts, query answers, dry-run writes, and backup restoration.
5. Switch client traffic to Sparkles once every verification check matches.
6. Retain the source store intact until production traffic stabilizes and rollback is no longer needed.

Export each RDF dataset as N-Quads to preserve both default and named graphs, load the dump offline in one pass, and run an integrity check before starting the server:

```sh
sparkles load --create --loc ./db export.nq.gz
sparkles check --loc ./db
sparkles serve --loc catalog=./db
```

Sparkles loads compressed N-Quads, N-Triples, Turtle, TriG, RDF/XML, JSON-LD, RDF Thrift, and RDF Protobuf natively ([Storage, loading, and mappings](../../features/storage-and-loading.md)). Inference rules, SHACL or ShEx shapes, search indexes, and authentication rules stay outside the RDF dump, so configure [Reasoning and rules](../../features/reasoning-and-rules.md), [SHACL, ShEx, and write guards](../../features/validation-and-guards.md), and [Access control and security](../../deploy/access-control.md) before testing queries.

## Verification endpoints

Once the parallel Sparkles server is running, verify dataset readiness, graph counts, query answers, dry-run writes, and shape conformance over HTTP before switching clients:

```http
GET  /$/ready/{dataset}
GET  /$/stats/{dataset}
POST /{dataset}/sparql
POST /{dataset}/update?dryRun=true
POST /{dataset}/shacl
```

Use `POST /{dataset}/update?dryRun=true` to test application write paths under real user credentials and active write guards without modifying committed data. See [HTTP and protocol API](../../reference/http-api.md) for authentication headers, error codes, and media types.

## Source-system playbooks

- **Apache Jena and Fuseki:** convert `config.ttl` and `shiro.ini`, dump TDB2 stores, and adopt Fuseki HTTP clients or the JVM library in [Apache Jena and Fuseki](fuseki-and-jena.md).
- **QLever and Oxigraph:** reload source RDF, verify numeric lexical identity, translate `ql:` extensions, and compare embedded runtimes in [QLever and Oxigraph](qlever-and-oxigraph.md).
- **Blazegraph and Ontotext GraphDB:** strip query hints, replace `bds:search`, GAS programs, and Elasticsearch connectors, and plan single-writer replication in [Blazegraph and GraphDB](blazegraph-and-graphdb.md).
- **Stardog:** replace live virtual SQL graphs with scheduled mapped loads, port ICV axioms to SHACL, and move stored queries in [Stardog](stardog.md).
- **Property graphs and Neo4j:** map nodes and edge properties to RDF 1.2, connect read-only openCypher and Bolt clients, and translate writes to SPARQL in [Property graphs and Neo4j](property-graphs.md).
- **Fluree:** export RDF data, review unsigned commits and single-writer boundaries in [Engine comparison](../../COMPARISON.md) and [Versions and branches](../../features/versions-and-branches.md), and rewrite JSON-LD queries in SPARQL.

## Rollback and readiness checklist

1. Compare default and named graph triple counts between the source store and Sparkles.
2. Diff SPARQL JSON result bags on representative queries for both term spelling and numeric equality.
3. Run SHACL or ShEx validation and dry-run updates under real caller roles to confirm grant boundaries.
4. Take a backup and run a restore drill on the target host ([Backup, restore, and replication](../../deploy/backup-and-replication.md)).
5. Time latency-sensitive queries under realistic concurrency against [Benchmarks](../../BENCHMARKS.md) and [Engine comparison](../../COMPARISON.md), keeping the source store intact until production traffic stabilizes.

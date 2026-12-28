---
description: Migrate RDF datasets, query hints, search indexes, reasoning rules, and validation shapes from Blazegraph or Ontotext GraphDB to Sparkles.
---

# Blazegraph and GraphDB

Blazegraph and Ontotext GraphDB power many long-running RDF deployments. Standard RDF data and SPARQL 1.1 queries move to Sparkles with minimal edits, while vendor optimizer hints, external search connectors, virtual SQL graphs, and multi-node consensus clusters require architectural adjustments. Sparkles has no published peer benchmarks against Blazegraph or GraphDB; consult [Benchmarks](../../BENCHMARKS.md) for Sparkles baselines and time representative queries on target hardware before cutover.

## Positioning and operational boundaries

- **Blazegraph:** an open-source Java triplestore built on RDF 1.1 and SPARQL 1.1 with custom optimizer hints, Gather-Apply-Scatter (GAS) graph programs, and quorum-replicated high availability, without newer RDF 1.2 or SHACL features.
- **Ontotext GraphDB:** a commercial Java RDF store offering multi-node clusters, Elasticsearch and Solr connectors, Ontop virtual SQL repositories, Kafka integration, and an enterprise workbench.
- **Sparkles:** an Apache-2.0 Rust binary with native OWL 2 EL, RL, QL, and DL reasoning, SHACL and ShEx write guards, commit-level branches, and embedded Tantivy, HNSW vector, and GeoSPARQL indexes. Sparkles runs one writer per dataset with optional asynchronous read replicas and manual promotion ([Backup, restore, and replication](../../deploy/backup-and-replication.md#replication)); it does not provide quorum write clusters, live virtual SQL graphs, or external Elasticsearch connectors.

## Moving from Blazegraph

Export each Blazegraph namespace as N-Quads, bulk-load offline, verify store integrity, and start the server:

```sh
sparkles load --create --loc ./db blazegraph-export.nq.gz
sparkles check --loc ./db
sparkles serve --loc catalog=./db
```

Replace Blazegraph query hints, extensions, and HA patterns before switching production clients:

| Blazegraph feature | Sparkles equivalent | Migration note |
|---|---|---|
| `hint:Query`, `hint:Prior` | Cost-based planner | Strip hints and inspect join order via `POST /{dataset}/explain`. |
| `bds:search` | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Configure target predicates and analyzers on the dataset text index. |
| GAS graph programs | [Paths and graph algorithms](../../features/paths-and-graph-algorithms.md) | Port BFS, shortest path, and PageRank to `SERVICE path:search` and `SERVICE algo:`. |
| Reification Done Right (RDR) | [RDF 1.2, provenance, and time](../../learn/statements-and-provenance.md) | Plain N-Quads drops RDR metadata; convert annotations to RDF 1.2 triple terms with `rdf:reifies`. |
| HA write quorum | [Backup, restore, and replication](../../deploy/backup-and-replication.md#replication) | Move to single-writer primary plus async read replicas, or retain Blazegraph when quorum failover is mandatory. |

## Moving from Ontotext GraphDB

Export each GraphDB repository as N-Quads while excluding inferred graphs so Sparkles computes clean closures from asserted triples, then bulk-load with `sparkles load` and run `sparkles check`.

Map GraphDB reasoning, validation, search, and virtualization features to Sparkles equivalents:

| GraphDB feature | Sparkles equivalent | Migration note |
|---|---|---|
| RDFS, OWL-Horst, OWL 2 RL | [Reasoning and rules](../../features/reasoning-and-rules.md) | Choose materialized closures, layered derived storage, or query-time reasoning. |
| External OWL 2 EL or DL tools | [OWL 2 classification](../../features/owl-classification.md) | Run tiered EL and DL classification and Manchester DL queries natively. |
| SHACL validation | [SHACL, ShEx, and write guards](../../features/validation-and-guards.md) | Attach existing shapes as write-time guards and preview commits with dry runs. |
| Lucene, Elasticsearch, Similarity | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Replace external connectors with embedded BM25, entity typeahead, and HNSW vector indexes. |
| Ontop virtual SQL repositories | [Storage, loading, and mappings](../../features/storage-and-loading.md) | Materialize SQL or Parquet exports on a schedule with R2RML, RML, or YARRRML mappings. |

## Verification endpoints and cutover checks

Inspect query plans, trigger rule materialization, test SHACL conformance, and verify SPARQL answers against the running server before switching clients:

```http
POST /{dataset}/explain
POST /$/reason/{dataset}
POST /{dataset}/shacl
POST /{dataset}/sparql
```

1. Compare asserted triple counts by named graph against the source repository.
2. Verify inferred triple counts under the selected reasoning profile.
3. Run dry-run updates (`POST /{dataset}/update?dryRun=true`) to verify SHACL write guards on valid and invalid writes.
4. Benchmark your slowest analytical and search queries on target hardware while keeping the source server available for rollback.

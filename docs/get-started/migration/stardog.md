---
description: Migrate RDF graphs, virtual data pipelines, reasoning profiles, ICV constraints, and stored queries from Stardog to Sparkles.
---

# Stardog

Stardog is a commercial knowledge graph platform built around virtualized enterprise data access, query-time reasoning, and multi-node clustering. Sparkles is an Apache-2.0 single-writer Rust engine with SPARQL 1.0 to 1.2, native OWL 2 reasoning and classification, SHACL and ShEx write guards, versioned branches, and embedded search. Sparkles has no published peer benchmarks against Stardog; inspect [Benchmarks](../../BENCHMARKS.md) for Sparkles baselines and measure representative queries on target hardware before cutover.

## Engine scope and boundaries

- **Stardog strengths:** live virtual graphs over relational databases and cloud warehouses, a BI/SQL endpoint for reporting tools, clustered high availability, and commercial support.
- **Sparkles scope:** one Apache-2.0 binary combining native OWL 2 EL, RL, QL, and DL classification, incremental views, Git-like dataset branches with dry-run write previews, embedded BM25, vector, and GeoSPARQL indexes, and scoped MCP and Ask workflows.
- **Architectural boundaries:** Sparkles runs one writer per dataset with optional asynchronous read replicas and manual promotion ([Backup, restore, and replication](../../deploy/backup-and-replication.md#replication)), does not serve live virtual SQL graphs, and does not expose a SQL/BI wire protocol.

## Data and virtual graphs

Export each Stardog database as N-Quads to preserve named graphs, bulk-load offline, verify store integrity, and start the server:

```sh
sparkles load --create --store ./db stardog-export.nq.gz
sparkles dataset verify --store ./db
sparkles serve --mount catalog=./db
```

Replace Stardog Virtual Graphs by exporting upstream relational or Parquet tables and materializing them into Sparkles on a schedule with R2RML, RML, or YARRRML mappings ([Storage, loading, and mappings](../../features/storage-and-loading.md)). Measured mapping throughput appears in [Loading and index builds](../../benchmarks/loading/RESULTS.md).

Replace BI/SQL reporting connectors with parameterized stored queries returning CSV or TSV, or read-only GraphQL views over HTTP:

```http
PUT  /api/v1/datasets/{dataset}/stored-queries/{name}
GET  /api/v1/datasets/{dataset}/stored-queries/{name}/run
POST /api/v1/datasets/{dataset}/graphql
```

## Feature mapping

| Stardog feature | Sparkles equivalent | Notes |
|---|---|---|
| SL, RDFS, RL, QL reasoning | [Reasoning and rules](../../features/reasoning-and-rules.md) | Choose RDFS on read, OWL 2 QL rewriting, Datalog, or materialized OWL 2 RL closures. |
| Ontology classification | [OWL 2 classification](../../features/owl-classification.md) | Run native EL and DL classification and reuse kept classifications across restarts. |
| Integrity Constraint Validation | [SHACL, ShEx, and write guards](../../features/validation-and-guards.md) | Port ICV axioms to SHACL or ShEx write guards and protected-branch gate suites. |
| `PATHS` queries | [Paths and graph algorithms](../../features/paths-and-graph-algorithms.md) | Rewrite path traversals with `SERVICE path:search`. |
| Full-text search | [Text, vector, entity, and spatial search](../../features/search-and-spatial.md) | Enable embedded BM25 search and query through `text:query`. |
| Stored queries and graph security | [Access control and security](../../deploy/access-control.md) | Move stored queries to `/api/v1/datasets/{dataset}/stored-queries` and map roles to dataset, graph, and triple grants. |

## Cutover and rollback

1. Compare asserted and inferred triple counts across default and named graphs against Stardog.
2. Send dry-run updates (`POST /{dataset}/update?dryRun=true`) to verify that ported SHACL or ShEx write guards reject invalid mutations.
3. Test stored queries and GraphQL endpoints under restricted caller roles to confirm grant enforcement.
4. Run a backup restore drill ([Backup, restore, and replication](../../deploy/backup-and-replication.md)) and keep Stardog intact until latency-sensitive workloads stabilize on Sparkles.

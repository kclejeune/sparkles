---
description: Compare Sparkles with Stardog and plan a migration of RDF graphs, reasoning rules, validation shapes and virtual data sources.
---

# Stardog

Stardog is a commercial knowledge graph platform centered on virtualized enterprise data
access, query-time reasoning and multi-node clustering. Sparkles is an Apache-2.0 single-writer
Rust engine covering SPARQL 1.0 to 1.2, native OWL 2 reasoning, SHACL and ShEx validation,
versioned branches and embedded search. Sparkles has no published peer benchmarks against
Stardog; review [Benchmarks](../BENCHMARKS.md) for Sparkles' baseline suites and measure your
own queries on target hardware before committing to a migration.

## Positioning and tradeoffs

- **Where Stardog differs:** Stardog provides live virtual graphs over relational databases
  and cloud warehouses, a BI/SQL endpoint for reporting tools, integrated clustering with
  automatic failover and commercial enterprise support.
- **Where Sparkles fits:** Sparkles ships in one Apache-2.0 binary with native OWL 2 EL, RL,
  QL and DL classification, incremental views, Git-like dataset branches with dry-run write
  previews, embedded full-text, vector and GeoSPARQL indexes and scoped MCP and Ask workflows.
- **Architectural boundaries:** Sparkles runs one writer per dataset with optional
  asynchronous read replicas and manual promotion, does not serve live virtual SQL graphs and
  does not expose a SQL/BI wire protocol.

## Data and virtual graph migration

1. Export each Stardog database as N-Quads to preserve named graphs and load the file into a
   fresh Sparkles store.

   ```sh
   sparkles load --create --loc ./db stardog-export.nq.gz
   ```

2. Plan replacements for Stardog Virtual Graphs. Export or query upstream relational or
   Parquet tables and materialize them into Sparkles using
   [R2RML, RML or YARRRML mappings](../USAGE.md#mappings-r2rml-rml-and-yarrrml). On shared
   Atlas (approximate), YARRRML mapping loads 1M rows to 4M triples in 2.88 s and Parquet
   mapping converts 10M rows to 20M triples in 11.6 s
   ([loading results](../benchmarks/loading/RESULTS.md#tables-through-mappings)).
3. Replace BI/SQL connectors with parameterized
   [stored queries](../server/README.md#stored-queries) returning CSV or TSV, or read-only
   [GraphQL](../server/README.md#graphql) views over the graph.

## Reasoning, validation and queries

- **Query-time reasoning and OWL profiles:** map Stardog's SL, RDFS, RL and QL reasoning
  modes to [Sparkles reasoning modes](../reasoning/README.md#choosing-a-reasoning-mode)
  (RDFS on read, OWL 2 QL query rewriting, Datalog or materialized OWL 2 RL closures). For
  full ontology hierarchy checks, run the native
  [OWL 2 classifier](../reasoning/owl-classification.md) and reuse kept classifications
  across restarts.
- **Integrity Constraint Validation (ICV):** translate Stardog ICV axioms into
  [SHACL or ShEx write guards](../reasoning/validation.md#write-time-validation) or
  [protected branch gate suites](../reasoning/validation.md#gate-suite-validation).
- **Path and full-text queries:** translate Stardog `PATHS` queries to
  [Sparkles path search](../search/README.md#path-search) and Stardog full-text queries to
  [BM25 search](../search/README.md#full-text-search).
- **Stored queries and named-graph security:** move Stardog stored queries into
  [Sparkles stored queries](../server/README.md#stored-queries) and map named-graph and
  role permissions to
  [graph and triple protections](../server/README.md#graph-and-triple-protections).

## Verification

Check asserted and inferred counts across named graphs, test SHACL guards on invalid writes,
verify caller grants under restricted roles and benchmark latency-sensitive queries on the
target host before retiring Stardog.

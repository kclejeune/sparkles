---
description: Compare Sparkles with Blazegraph and Ontotext GraphDB and plan a migration of RDF data, search, rules and validation.
---

# Blazegraph and GraphDB

Blazegraph and Ontotext GraphDB power many long-running RDF deployments. Standard RDF data
and SPARQL 1.1 queries move to Sparkles with minimal edits, while vendor query hints,
external search connectors, virtual SQL graphs and multi-node clusters require design changes.
Sparkles has no published peer benchmarks against Blazegraph or GraphDB; use
[Benchmarks](../BENCHMARKS.md) to gauge Sparkles behavior on standard suites and benchmark
your own queries before cutting over.

## Positioning and tradeoffs

- **Blazegraph:** an open-source Java triplestore widely deployed in legacy Wikidata Query
  Service instances, built on RDF 1.1 and SPARQL 1.1 with custom query hints,
  Gather-Apply-Scatter (GAS) graph programs and a quorum-replicated high-availability mode,
  without newer RDF 1.2 or SHACL features.
- **Ontotext GraphDB:** a commercial Java RDF store providing multi-node clusters,
  Elasticsearch and Solr connectors, Ontop-based virtual SQL graphs, Kafka integration and an
  enterprise workbench with federation support.
- **Sparkles:** an Apache-2.0 Rust binary with native OWL 2 EL, RL, QL and DL reasoning, SHACL
  and ShEx write guards, commit-level branches and embedded Tantivy, HNSW vector and GeoSPARQL
  indexes. Sparkles uses a single writer per dataset with optional asynchronous read replicas
  and does not provide multi-node consensus clustering, live virtual SQL graphs or external
  Elasticsearch connectors.

## Moving from Blazegraph

1. Export each namespace as N-Quads from Blazegraph and load the dump into Sparkles.

   ```sh
   sparkles load --create --loc ./db blazegraph-export.nq.gz
   ```

2. Remove `hint:Query` and `hint:Prior` optimizer hints from saved SPARQL queries. Inspect
   converted query plans with [query explain](../querying/README.md#explaining-queries) to
   verify join order.
3. Replace Blazegraph extensions with Sparkles equivalents:
   - **`bds:search`:** switch to [full-text search](../search/README.md#full-text-search) over
     configured predicates and analyzers.
   - **GAS graph traversals:** translate breadth-first, shortest-path and PageRank workloads
     to [path search](../search/README.md#path-search) and
     [graph algorithms](../guides/analyze.md).
   - **Reification and statement metadata:** Blazegraph RDR places statements directly in
     subject position, whereas RDF 1.2 places triple terms in object position linked via
     `rdf:reifies`; verify that your export format preserves statement annotations (plain
     N-Quads exports drop RDR annotations unless converted) and rewrite RDR queries for
     [RDF 1.2 formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats).
4. Replace high-availability write quorums with a single primary writer backed by
   [asynchronous read replicas](../operations/README.md#replication) and
   [incremental backups](../operations/README.md#backups), or keep Blazegraph where quorum
   leader failover is mandatory.

## Moving from Ontotext GraphDB

1. Export each repository as N-Quads (excluding inferred graphs so Sparkles computes clean
   closures from asserted data) and load it with `sparkles load`.
2. Map reasoning rulesets and ontologies:
   - **RDFS, OWL-Horst and OWL 2 RL:** choose materialized closures, separate derived-layer
     storage or query-time reasoning in
     [choosing a reasoning mode](../reasoning/README.md#choosing-a-reasoning-mode).
   - **OWL 2 EL and DL ontologies:** classify directly with the native
     [OWL 2 classifier](../reasoning/owl-classification.md) instead of external Protégé or
     ROBOT pipelines.
3. Port validation and search integrations:
   - **SHACL validation:** load existing SHACL shapes as
     [write-time validation guards](../reasoning/validation.md#write-time-validation) and
     verify any custom constraints against
     [reasoning and validation limits](../guides-limitations.md#reasoning-and-validation).
   - **Lucene, Elasticsearch and Similarity connectors:** replace external search connectors
     with embedded [BM25 full-text](../search/README.md#full-text-search),
     [entity typeahead](../search/README.md#entity-search) and
     [HNSW vector search](../search/README.md#vector-search-and-embeddings).
   - **Virtual SQL repositories:** materialize relational tables into Sparkles through
     [R2RML, RML or YARRRML mappings](../USAGE.md#mappings-r2rml-rml-and-yarrrml) on a load
     schedule, since Sparkles does not serve live virtual SQL graphs.

## Verification

Compare asserted triple counts by named graph, verify inferred triple counts under the chosen
reasoning profile, run SHACL validation on a sample write and time your slowest analytical
and search queries against the source server before switching clients.

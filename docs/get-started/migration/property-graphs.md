---
description: Map labeled property graphs such as Neo4j to RDF 1.2 in Sparkles, connect read-only openCypher and Bolt clients, and port queries to SPARQL.
---

# Property graphs and Neo4j

Labeled property graphs such as Neo4j store nodes and directed relationships with inline key-value properties and query them with Cypher or GQL. Sparkles stores RDF 1.2 graphs queried with SPARQL and a read-only openCypher subset over HTTP and Bolt, adding global IRI identity, OWL 2 reasoning, SHACL write guards, and versioned branches. No published benchmarks compare Sparkles against Neo4j; see [Benchmarks](../../BENCHMARKS.md) for Sparkles path-search and graph-algorithm measurements.

## Model mapping

Nodes, labels, relationships, and inline edge properties map directly onto RDF 1.2 triples and triple terms. For example, a Person node with name Ada maps to `ex:ada a ex:Person ; ex:name "Ada"`, and a WORKS_AT edge with a 2022 start year annotates `ex:ada ex:worksAt ex:acme` with `ex:since 2022`.

| Property graph concept | RDF 1.2 equivalent | Notes |
|---|---|---|
| Node and ID | Subject IRI | Global IRIs merge external vocabularies without ID remapping. |
| Node labels | `rdf:type` triples | Multiple labels map directly to multiple RDFS or OWL classes. |
| Node properties | Literal triples | Typed literals and language tags attach directly to the subject IRI. |
| Directed edge | Triple `(s, p, o)` | Relationship types become IRI predicates. |
| Edge properties | RDF 1.2 triple terms or claim nodes | OpenCypher reads edge properties from RDF 1.2 reifiers ([RDF 1.2, provenance, and time](../../learn/statements-and-provenance.md)). |

Global IRIs and built-in OWL 2 and SHACL enforcement simplify schema governance across sources, while Neo4j retains native Cypher/GQL writes, a wider standalone Graph Data Science catalog, and multi-node clustering.

## Export and bulk load

Export nodes and relationships from Neo4j as CSV or Parquet files with stable node IDs. For prototypes, load tables directly; for production graphs, write a YARRRML or RML mapping to emit stable IRIs, `rdf:type` classes, and relationship or claim nodes ([Storage, loading, and mappings](../../features/storage-and-loading.md)). Because RML-star is unimplemented, load RDF 1.2 triple terms directly from RDF 1.2 Turtle or N-Quads, or write them through SPARQL Update.

Bulk-load the mapped graph offline, check integrity, and start the server with the Bolt listener enabled when existing Neo4j read drivers will connect:

```sh
sparkles load --create --store ./db --mapping graph.yarrrml
sparkles dataset verify --store ./db
sparkles serve --mount catalog=./db --bolt-bind 127.0.0.1:7687 --bolt-default-dataset catalog
```

See [Configuration and sizing](../../deploy/configure.md) and [Access control and security](../../deploy/access-control.md) before binding Bolt outside loopback.

## OpenCypher and Bolt

Sparkles serves read-only openCypher over HTTP alongside dataset-level Cypher settings (`namespace`, preferred `languages`, and `multi-valued` behavior):

```http
POST /api/v1/datasets/{dataset}/cypher
GET  /api/v1/datasets/{dataset}/settings/cypher
PUT  /api/v1/datasets/{dataset}/settings/cypher
```

Every Cypher query runs under the caller's dataset grants, graph views, and memory budgets. When `--bolt-bind` is enabled, Neo4j drivers connect over Bolt for auto-commit reads, read transactions, bookmarks, and streamed results. Cypher write clauses fail, and Neo4j index, constraint, user, and most `SHOW` commands have no Cypher counterpart; perform all data writes through SPARQL Update or Graph Store endpoints ([HTTP and protocol API](../../reference/http-api.md)).

## Cypher to SPARQL translation

Queries that write data, call federated endpoints, or use SPARQL-only extensions move to SPARQL. Print the compiled SPARQL for an existing Cypher read query to get a starting point:

```sh
sparkles graph cypher --sparql \
  'MATCH (p:Person)-[:WORKS_AT]->(o:Organization) WHERE o.country = "DE" RETURN p.name, o.name LIMIT 20'
```

A hand-written SPARQL adaptation against mapped RDF predicates and required name triples:

```sparql
PREFIX ex: <https://example.org/>

SELECT ?personName ?orgName WHERE {
  ?p a ex:Person ;
     ex:name ?personName ;
     ex:worksAt ?o .
  ?o a ex:Organization ;
     ex:country "DE" ;
     ex:name ?orgName .
}
LIMIT 20
```

- **Variable-length paths:** rewrite bounded walks such as `-[:KNOWS*1..4]->` to `ex:knows{1,4}` and add `DISTINCT` when only endpoints matter, because Cypher never repeats an edge within one path; use `SERVICE path:search` when the query needs the edge sequence ([Paths and graph algorithms](../../features/paths-and-graph-algorithms.md)).
- **Graph algorithms:** map PageRank, connected components, Leiden, Louvain, betweenness, k-core, and FastRP to `SERVICE algo:` ([Paths and graph algorithms](../../features/paths-and-graph-algorithms.md)).
- **Hybrid search:** combine graph patterns with embedded BM25 full-text, HNSW vector, and GeoSPARQL predicates in one query ([Text, vector, entity, and spatial search](../../features/search-and-spatial.md)).

## Cutover and rollback

1. Compare entity counts per class, relationship counts per predicate, and edge-property counts against the Neo4j export.
2. Add SHACL shapes as write guards for required node and edge fields ([SHACL, ShEx, and write guards](../../features/validation-and-guards.md)).
3. Verify read-only Bolt driver behavior, SPARQL answer parity, and multi-hop traversal latency before retiring the source Neo4j cluster.

---
description: Compare labeled property graphs such as Neo4j with RDF 1.2 in Sparkles, map graph exports and translate Cypher queries to SPARQL.
---

# Property graphs and Neo4j

Labeled property graphs (LPGs) such as Neo4j store nodes and directed edges with inline
key-value properties and query them with Cypher or GQL. Sparkles stores RDF 1.2 graphs queried
with SPARQL and a read-only openCypher subset, adding global IRI identity, OWL 2 reasoning, SHACL validation and branches. No
published benchmarks compare Sparkles against Neo4j; see [Benchmarks](../BENCHMARKS.md) for
Sparkles' path search and graph algorithm timings.

## Model mapping

How do labeled property-graph nodes, relationships and edge properties translate to RDF 1.2
triples and triple terms?

```mermaid
flowchart TD
  N1["LPG node: Person with name Ada"] --> R1["IRI subject: ex:ada a ex:Person ; ex:name Ada"]
  E1["LPG edge: WORKS_AT with since 2022"] --> R2["RDF 1.2 triple term: ex:ada ex:worksAt ex:acme with ex:since 2022"]
```

- **Nodes and properties:** each node becomes an IRI subject, node labels become `rdf:type`
  triples and node properties become literal triples.
- **Edges and edge properties:** each relationship becomes a triple; edge weights, timestamps
  and confidence scores attach via RDF 1.2 triple terms or explicit claim nodes
  ([statements about statements](../learn/rdf-graphs.md#statements-about-statements)).
- **Standards versus LPG tradeoffs:** global IRIs merge external schemas without ID mapping,
  and OWL 2 plus SHACL run inside the store; Neo4j keeps native Cypher/GQL ergonomics, a wider
  standalone Graph Data Science catalog and multi-node clustering.

## Exporting and mapping graph data

1. Export nodes and relationships from Neo4j as CSV or Parquet files with stable node IDs.
2. Convert tables directly with CSV loading for prototypes, or write a
   [YARRRML or RML mapping](../USAGE.md#mappings-r2rml-rml-and-yarrrml) to assign stable IRIs,
   `rdf:type` classes and explicit relationship or claim nodes for edge properties (RML-star is
   unimplemented; load RDF 1.2 triple terms directly from RDF 1.2 Turtle or N-Quads or write
   them via SPARQL Update).
3. Load the mapped data into a fresh store.

   ```sh
   sparkles load --create --loc ./db --mapping graph.yarrrml
   ```

See [comparison with tables and property graphs](../learn/rdf-graphs.md#comparison-with-tables-and-property-graphs)
for worked examples of nodes, edge annotations and named graphs.

## Running Cypher

Sparkles runs read-only openCypher queries over the RDF data at
[`/{ds}/cypher`](../API.md#cypher) and with [`sparkles cypher`](../USAGE.md#cypher). Edge
properties come from RDF 1.2 reifiers, so claim nodes appear as ordinary nodes. Changes to
the data use SPARQL Update.

Neo4j's drivers connect to the [Bolt listener](../USAGE.md#neo4j-drivers-over-bolt), which is
off by default. It answers reads in auto-commit queries and transactions, with bookmarks and
streamed results. A write clause fails, and indexes, constraints, users and most `SHOW` commands
of Neo4j have no counterpart in Cypher.

## Translating Cypher to SPARQL

Queries that Sparkles does not run as Cypher, and queries that need SPARQL features, can be
rewritten by hand. The option `sparkles cypher --sparql` prints the SPARQL form of a query as
a start. Node-edge match patterns rewrite to SPARQL triple patterns:

```cypher
MATCH (p:Person)-[:WORKS_AT]->(o:Organization)
WHERE o.country = "DE"
RETURN p.name, o.name
LIMIT 20
```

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

- **Variable-length paths:** rewrite `-[:KNOWS*1..4]->` to the ARQ path range
  `ex:knows{1,4}`, which returns one row per walk. Cypher never reuses a relationship within
  one path, so counts can differ on cyclic graphs. Add `DISTINCT` when only the endpoints
  matter, or use [path search](../search/README.md#path-search) when the query needs the edge
  sequence.
- **Graph algorithms:** map PageRank, connected components, BFS, label propagation, triangle
  count, k-core and FastRP to [Sparkles graph algorithms](../guides/analyze.md).
- **Hybrid search:** combine graph patterns with embedded
  [full-text](../search/README.md#full-text-search),
  [vector](../search/README.md#vector-search-and-embeddings) and
  [GeoSPARQL](../search/README.md#geosparql) predicates in one SPARQL query.

## Verification

Compare counts of entities per class, relationships per predicate and edge annotations against
the export. Add [SHACL shapes](../reasoning/validation.md) for required node and edge fields,
then verify query answers and latency on representative multi-hop traversals.

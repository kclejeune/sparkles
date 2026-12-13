---
description: BM25 full-text search, HNSW vector search, hybrid ranking, ontology entity search, path search, graph algorithms and GeoSPARQL 1.1.
---

# Search and graph analysis

Sparkles runs BM25 full-text search, HNSW vector search, hybrid reciprocal rank fusion, typo-tolerant ontology entity search, weighted path search, graph algorithms, and GeoSPARQL 1.1 queries inside SPARQL or dedicated HTTP endpoints. SPARQL operators use the query's snapshot and access grants. Full-text queries can read retained commits and snapshots pinned with text. Entity typeahead uses the current branch head.

![Text and vector ranks feed hybrid search. Spatial and graph queries run separately, and entity typeahead reads a branch head.](../images/search-graph-overview.svg)

## Search

Full-text, vector, hybrid, path, and graph-algorithm operators execute inside SPARQL queries and join with surrounding patterns. Entity search provides typeahead lookup for ontology browsers and editors.

### Full-text search

Full-text search implements a BM25 subset of Jena's `text:query` backed by Tantivy under the default `text` feature ([API.md](../API.md#full-text-search)).

| Area | Behavior |
|---|---|
| Indexing and commits | Indexes each quad as one document, staging writes immediately and committing on the next search or a 1-second timer while bulk commits update only changed documents. |
| Querying and analyzers | Supports bound query variables, join-pushed candidate subjects, Snowball stemmers, 29 optional Lucene-compatible analyzers (28 languages plus CJK), and Kuromoji, Nori, and SmartChinese dictionary segmenters with `.user.txt` user dictionaries. |
| Online config and history | `PUT /$/text/{ds}` and `/rebuild` run online while writes continue; searches see in-transaction writes, retained commits, and `text: true` snapshots ([API.md](../API.md#named-snapshots-and-retention)). |

Across 1,590 stemmed queries in nine languages, 1,576 match Fuseki exactly while the remaining 14 consist solely of stop words.

### Entity search

`GET /$/ontology/{ds}/search` and the Python, Node.js, and JVM ontology handles provide typo-tolerant typeahead over OWL/RDFS classes, properties, individuals, datatypes, and SKOS concepts, schemes, and collections ([API.md](../API.md#ontology)). The lazy per-branch index folds case, diacritics, and punctuation across labels, synonyms, short forms, and definitions, tolerates 1–2 Levenshtein edits via prefix-pruning automata, ranks hits deterministically, updates incrementally from commits, and enforces caller grants. On ChEBI lite the [index build](../benchmarks/entity-search/RESULTS.md#index-build-and-memory) took 1.3 s. With the index built, [typeahead latency](../benchmarks/entity-search/RESULTS.md#typeahead-latency) across 7,800 searches was 8.34 ms at p99, or 8.92 ms for the two-typo subset.

### Vector search and embeddings

| Capability | Behavior and reference |
|---|---|
| Literals and SPARQL search | Stores `spk:vector` or `spk:vectorB64` literals with `spk:cosine`, `spk:dot`, and `spk:euclidean`. `spk:vectorSearch` returns top-`k` matches; `ORDER BY DESC(spk:cosine(?v, C)) LIMIT k` runs exact search. |
| Quantized filtered HNSW | Packs one predicate into memory-mapped `.spkv` v2 files (`PUT /$/vector/{ds}/{name}`, `sparkles index vector`) supporting `sq8` (default), `f32`, `f16`, `bq`, and `pq` with exact `f32` rescoring, graph-filtered traversal, and a 32 MiB per-generation result cache ([API.md](../API.md#vector-indexes)). |
| Embeddings and hybrid search | Background workers embed changed literals via OpenAI-compatible endpoints or local `embed-local` Candle models (BERT, XLM-RoBERTa, NomicBERT, Qwen3) ([API.md](../API.md#embeddings-on-write)). `spk:hybridSearch` fuses `text:query` and `spk:vectorSearch` via reciprocal rank fusion ([API.md](../API.md#hybrid-text-and-vector-search)). |

This example needs the default text feature and a fresh directory. It builds a
text index and a three-dimensional vector index from one document. The vectors
are literals, so the example needs no embedding model.

```sh
cat > freight.ttl <<'EOF'
@prefix ex: <http://example.org/> .
ex:shipment ex:title "Cold chain freight" ;
    ex:emb "[0.1, -0.2, 0.3]"^^<urn:x-sparkles:vector> .
ex:alice ex:knows ex:bob .
ex:bob ex:knows ex:dave .
EOF
sparkles load --loc ./freight freight.ttl
sparkles index text build --loc ./freight --predicate http://example.org/title
sparkles index vector create --loc ./freight --name emb --predicate http://example.org/emb --dim 3
```

Save the query as `hybrid.rq` and run `sparkles query --loc ./freight --query hybrid.rq`.
The shipment ranks first in both lists.

```sparql
PREFIX ex: <http://example.org/>
PREFIX spk: <urn:x-sparkles:>
SELECT ?doc ?score ?textRank ?vecRank WHERE {
  (?doc ?score ?textRank ?vecRank) spk:hybridSearch (
    (ex:title "freight" 10)
    (ex:emb "[0.1, -0.2, 0.3]"^^spk:vector 10)
    10
  ) .
}
```

In the web UI, the [embedding map](../visualization/explore-and-query.md#embedding-map) projects stored vectors to 2D so clusters can be selected into queries or graphs.

![Embedding map projecting 6,000 64-dimensional freight shipment vectors to 2D by cargo class, with a lasso selecting 1,171 shipments for Use in query or Open as graph](../images/embedding-map.png)

### Path search

`SERVICE path:search` finds one shortest path, all shortest paths, `k` shortest paths (Yen's algorithm), or length-bounded paths over selected predicates, all triples, or nested patterns ([API.md](../API.md#path-search), [path finder](../specs/U09-path-finder.md#outcome)). Unweighted single pairs run bidirectional BFS; weighted RDF 1.2 reifier paths run Dijkstra or Pareto-pruned `(node, length)` search under `path:maxLength` (exact sums within a 2²⁸ weight ratio), with `path:excludePredicate`, `path:maxDegree`, and caller grant enforcement.

Save this query as `path.rq` and run `sparkles query --loc ./freight --query path.rq`
against the same dataset. The two rows describe the edges from Alice to Bob and
from Bob to Dave, in that order.

```sparql
PREFIX path: <urn:x-sparkles:path#>
PREFIX ex: <http://example.org/>
SELECT ?path ?i ?s ?o WHERE {
  SERVICE path:search {
    [] path:source ex:alice ;
       path:target ex:dave ;
       path:predicate ex:knows ;
       path:algorithm path:allShortest ;
       path:pathIndex ?path ;
       path:edgeIndex ?i ;
       path:edgeSubject ?s ;
       path:edgeObject ?o .
  }
}
ORDER BY ?path ?i
```

![Resource explorer with the Paths panel listing three shortest foaf:knows paths from Freya Lindqvist to Lukáš Novák across ten people, drawn with numbered edge overlays](../images/path-finder.png)

### Graph algorithms

`SERVICE algo:<name>`, `sparkles algo`, `POST /$/algo/{ds}/run`, MCP `graph_algorithm`, and Python/Node.js bindings run PageRank, personalized PageRank, betweenness centrality, WCC, SCC, label propagation, Louvain and Leiden communities, node similarity, triangle counting, local clustering coefficient, k-core, BFS, SSSP, FastRP, and node2vec ([API.md](../API.md#graph-algorithms), [algorithm details](../specs/F14-graph-algorithms.md#outcome)). Runs execute over CSR projections cached per view in `algo.json` under caller grants and memory admission, with batched cancellable write-back and UI algorithm lenses ([USAGE.md](../USAGE.md#algorithm-lenses)).

![The resource explorer with algorithm lenses sizing nodes by PageRank and colouring them by Leiden communities beside a score and community-size legend](../images/explore-algo-lenses.png)

## GeoSPARQL

GeoSPARQL 1.1 and Apache Jena spatial functions run over an exact per-dataset spatial index under the default `geo` feature.

### Geometry literals and functions

| Area | Support |
|---|---|
| Serializations and CRSs | `geo:wktLiteral`, `geo:geoJSONLiteral`, `geo:gmlLiteral` (GML 3.2; arcs densified within 0.1 m), and `geo:kmlLiteral` (KML 2.2) across CRS84, CRS84h, EPSG:4326/4979, Web Mercator, 120 UTM zones, `--geo-crs` proj4, `geo-epsg`, and NTv2/NADCON shift grids ([API.md](../API.md#geosparql)). |
| Functions and aggregates | All 24 DE-9IM relations, `relate`, hulls, overlays, accessors, `boundingCircle`, `isSimple`, six `geof:agg…` aggregates, geodesic WGS 84 `distance`/`area`/`length`/`perimeter`, and local-projection `buffer` ([API.md](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion)). |

### Spatial index and queries

| Mechanism | Behavior |
|---|---|
| Packed Hilbert R-tree | Configured via `geo.json`, `/$/geo/{ds}`, `sparkles index geo`, or `serve --geo`. Stores checksummed v4 R-tree and metric columns in `gen-NNNN/geo/` plus a `--geo-mb` overlay, indexing W3C `wgs84_pos:lat`/`long` pairs by default. |
| Indexed queries and rewrite | Accelerates Jena `spatial:`/`spatialF:`, `spatial:equals`, spatial `FILTER`s, spatial joins, constant and `LATERAL` per-row k-NN `ORDER BY`, QLever `SERVICE spatialSearch:`, opt-in `queryRewrite`, and `GET /{ds}/geo?bbox=…` tiles ([API.md](../API.md#spatial-joins-and-nearest-neighbours)). |

Regions with 32+ vertices persist polygon approximations to skip exact tests ([optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations)). Spatial files map directly on open, rebuild automatically if damaged, and are excluded from backups and clones. `EXPLAIN` reports `SpatialScan`, `SpatialPf`, `SpatialJoin`, and `SpatialKnn` plans. For example, this query uses `SpatialKnn` to return the ten nearest places to Dubai.

```sparql
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
SELECT ?place ?wkt
WHERE {
  ?place geo:hasGeometry/geo:asWKT ?wkt .
}
ORDER BY geof:metricDistance(?wkt, "POINT(55.2708 25.2048)"^^geo:wktLiteral)
LIMIT 10
```

![The resource explorer showing a freight company's graph as a world map, with arcs from its head office in Dubai to its offices, partners and employees on six continents, coloured by predicate](../images/map-arcs.png)

## Configuration and usage

Index CLI tools live in [USAGE.md](../USAGE.md#command-line-tools), environment switches in [ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), HTTP schemas in [API.md](../API.md#full-text-search), and engine optimizations in [OPTIMIZATIONS.md](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations) and [ARCHITECTURE.md](../ARCHITECTURE.md#derived-data-search-schema-and-inference).

## Known gaps

### Search and graph algorithms

| Area | Current limitation |
|---|---|
| Entity search | The in-memory index builds on demand per branch and accepts neither `at` nor `inferences`. Token boundaries include spaces, punctuation, camel case and digits. |
| Full-text search | Sparkles lacks `ThaiAnalyzer` and recognizes only a subset of Fuseki language tags. The `zh-dict` option in `sparkles index dict` uses jieba. |
| Text indexing | The store scores individual quads with BM25 and cannot combine fields into a BM25F document. Writes commit individually during configuration builds. |
| Vector search | The CLI lacks `--quantization`. HNSW catch-up can scan previously indexed rows. Half-precision recall is unmeasured for Euclidean and offset dot-product data. |
| Weighted paths | Unbounded searches with multiple targets and cycle-closing Yen spurs run from one end. If weights differ by more than a factor of about 2²⁸, rounding can hide tied paths. |
| Graph algorithms | Weighted betweenness requires finite positive weights. Write-back lacks deadline and queue ordering guarantees. The UI lacks algorithm-name completion and Sparkles has no openCypher procedures. |
| Graphalytics | Coverage is limited to small breadth-first search, weakly connected components and PageRank examples. |

### GeoSPARQL

EPSG lookup uses the `geo-epsg` proj4 table, which covers part of the EPSG
database. The server CLI lacks `--geo-grids DIR`. Sparkles does not support
GML solids, 3D constructions, exact curve arithmetic, line unions that split
at intersections or a [Jena-compatible geometry mode](../COMPARISON.md#geosparql).

## Roadmap

The [roadmap](../ROADMAP.md) covers search, graph analysis and spatial queries.
See the designs for [text indexing](../specs/F03-full-text-search/SPEC.md),
[vector search](../specs/F04-vector-search.md), [path search](../specs/F07-path-search.md)
and [GeoSPARQL](../specs/G01-geosparql/SPEC.md) for algorithm details.

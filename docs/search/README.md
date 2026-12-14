---
description: BM25 full-text search, HNSW vector search, hybrid ranking, ontology entity search, path search, graph algorithms and GeoSPARQL 1.1.
---

# Search and graph analysis

Sparkles runs BM25 full-text search, HNSW vector search, hybrid rank fusion, typo-tolerant entity search, weighted path search, graph algorithms, and GeoSPARQL 1.1 inside SPARQL or HTTP. SPARQL operators honor the query snapshot and grants; text queries read retained commits and `text: true` snapshots, while entity typeahead reads the branch head.

![Search and graph analysis overview across text, vector, hybrid, spatial, graph, and entity search](../images/search-graph-overview.svg)

## Search

Sparkles runs text, vector, hybrid, path, and graph-algorithm operators inside SPARQL so scores and traversals join with triple patterns.

### Full-text search

The default `text` feature implements a Tantivy-backed BM25 subset of Jena `text:query` ([API.md](../API.md#full-text-search)).

- Indexing stores one document per quad, stages writes immediately, commits on the next search or a 1 s timer, and updates changed documents only during bulk commits.
- Query execution supports bound variables, join-pushed candidate subjects, Snowball stemmers, 29 Lucene-compatible analyzers (28 languages plus CJK), and Kuromoji, Nori, and SmartChinese segmenters with `.user.txt` dictionaries, matching Fuseki on 1,576 of 1,590 stemmed queries across 9 languages (with 14 stop-word-only differences).
- `PUT /$/text/{ds}` and `/rebuild` run online, and searches read in-transaction writes, retained commits, and `text: true` snapshots ([API.md](../API.md#named-snapshots-and-retention)).

### Entity search

`GET /$/ontology/{ds}/search` and Python, Node.js, and JVM ontology handles serve typo-tolerant typeahead over OWL/RDFS classes, properties, individuals, datatypes, and SKOS concepts, schemes, and collections ([API.md](../API.md#ontology)). The lazy per-branch index folds case/diacritics/punctuation across labels, synonyms, short forms, and definitions, tolerates 1–2 Levenshtein edits via prefix-pruning automata, updates incrementally, and enforces grants. On ChEBI lite: 1.3 s [index build](../benchmarks/entity-search/RESULTS.md#index-build-and-memory) and 8.34 ms p99 [typeahead](../benchmarks/entity-search/RESULTS.md#typeahead-latency) across 7,800 searches (8.92 ms for 2-typo).

### Vector search and embeddings

- `spk:vector` and `spk:vectorB64` literals work with `spk:cosine`, `spk:dot`, and `spk:euclidean`. `spk:vectorSearch` returns top-`k` matches, and `ORDER BY DESC(spk:cosine(?v, C)) LIMIT k` runs exact search.
- Filtered HNSW uses memory-mapped `.spkv` v2 files per predicate (`PUT /$/vector/{ds}/{name}`, `sparkles index vector`) with `sq8` (default), `f32`, `f16`, `bq`, and `pq` quantization, exact `f32` rescoring, graph-filtered traversal, and a 32 MiB per-generation cache ([API.md](../API.md#vector-indexes)).
- Background workers embed changed literals via OpenAI-compatible endpoints or local `embed-local` Candle models (BERT, XLM-RoBERTa, NomicBERT, and Qwen3; [API.md](../API.md#embeddings-on-write)), and `spk:hybridSearch` fuses `text:query` and `spk:vectorSearch` with reciprocal rank fusion ([API.md](../API.md#hybrid-text-and-vector-search)).

Build local text and 3D vector indexes without an embedding model:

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

Run `sparkles query --loc ./freight --query hybrid.rq`:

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

The UI [embedding map](../visualization/explore-and-query.md#embedding-map) projects vectors to 2D for lasso selection into queries or graphs.

![Embedding map projecting 6,000 freight vectors to 2D with a lasso selection](../images/embedding-map.png)

### Path search

`SERVICE path:search` finds one, all, `k` shortest (Yen), or length-bounded paths over predicates, all triples, or nested patterns ([API.md](../API.md#path-search), [spec](../specs/U09-path-finder.md#outcome)). Unweighted pairs use bidirectional BFS; weighted RDF 1.2 reifier paths use Dijkstra or Pareto-pruned `(node, length)` search under `path:maxLength` (exact sums within 2²⁸ weight ratio), with `path:excludePredicate`, `path:maxDegree`, and grants.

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

![Explore Paths panel showing three shortest foaf:knows paths](../images/path-finder.png)

### Graph algorithms

`SERVICE algo:<name>`, `sparkles algo`, `POST /$/algo/{ds}/run`, MCP `graph_algorithm`, and Python/Node.js run PageRank, personalized PageRank, betweenness, WCC, SCC, label propagation, Louvain, Leiden, node similarity, triangle counting, local clustering, k-core, BFS, SSSP, FastRP, and node2vec ([API.md](../API.md#graph-algorithms), [spec](../specs/F14-graph-algorithms.md#outcome)) over CSR projections cached in `algo.json` under grants and memory admission, with batched cancellable write-back and UI lenses ([USAGE.md](../USAGE.md#algorithm-lenses)).

![Explore algorithm lenses sizing nodes by PageRank and colouring by Leiden communities](../images/explore-algo-lenses.png)

## GeoSPARQL

Sparkles runs GeoSPARQL 1.1 and Jena spatial functions over a Hilbert R-tree under the default `geo` feature.

### Geometry literals and functions

- Geometry literals support `geo:wktLiteral`, `geo:geoJSONLiteral`, `geo:gmlLiteral` (GML 3.2, with arcs densified within 0.1 m), and `geo:kmlLiteral` (KML 2.2) across CRS84, CRS84h, EPSG:4326 and 4979, Web Mercator, 120 UTM zones, `--geo-crs` proj4 definitions, `geo-epsg`, and NTv2 or NADCON shift grids ([API.md](../API.md#geosparql)).
- Functions and aggregates cover all 24 DE-9IM relations, `relate`, hulls, overlays, accessors, `boundingCircle`, `isSimple`, 6 `geof:agg…` aggregates, geodesic WGS 84 `distance`, `area`, `length`, and `perimeter`, and local-projection `buffer` ([API.md](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion)).

### Spatial index and queries

- The Hilbert R-tree is configured via `geo.json`, `/$/geo/{ds}`, `sparkles index geo`, or `serve --geo`, storing checksummed v4 R-tree and metric columns in `gen-NNNN/geo/` plus a `--geo-mb` overlay and indexing `wgs84_pos:lat` and `long` by default.
- Spatial queries accelerate Jena `spatial:` and `spatialF:`, `spatial:equals`, spatial `FILTER`s, spatial joins, constant and `LATERAL` k-NN `ORDER BY`, QLever `SERVICE spatialSearch:`, opt-in `queryRewrite`, and `GET /{ds}/geo?bbox=…` ([API.md](../API.md#spatial-joins-and-nearest-neighbours)).

Regions ≥32 vertices persist polygon approximations ([optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations)). Files mmap on open, auto-rebuild if damaged, and skip backups/clones. `EXPLAIN` emits `SpatialScan`, `SpatialPf`, `SpatialJoin`, and `SpatialKnn`:

```sparql
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
SELECT ?place ?wkt
WHERE { ?place geo:hasGeometry/geo:asWKT ?wkt . }
ORDER BY geof:metricDistance(?wkt, "POINT(55.2708 25.2048)"^^geo:wktLiteral)
LIMIT 10
```

![World map showing predicate-coloured great-circle arcs from Dubai across six continents](../images/map-arcs.png)

## Configuration and usage

See [USAGE.md](../USAGE.md#command-line-tools), [ENVIRONMENT.md](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), [API.md](../API.md#full-text-search), [OPTIMIZATIONS.md](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations), and [ARCHITECTURE.md](../ARCHITECTURE.md#derived-data-search-schema-and-inference).

## Known gaps

### Search and graph algorithms

- Entity search builds lazily in memory per branch without `at` or `inferences` support (splitting on spaces, punctuation, camel case, and digits). Full-text search omits `ThaiAnalyzer`, recognizes a subset of Fuseki language tags, uses jieba for `zh-dict`, scores quads with BM25 rather than BM25F, and commits config builds per write.
- The CLI lacks `--quantization`, HNSW catch-up can rescan rows, and `f16` recall is unmeasured for Euclidean or offset dot-product metrics. Unbounded multi-target paths and cycle-closing Yen spurs run one-sided, and weight ratios above 2²⁸ can hide ties. Weighted betweenness requires finite positive weights, write-back lacks deadline and queue ordering, the UI lacks algorithm completion, Sparkles omits openCypher, and Graphalytics covers small BFS, WCC, and PageRank only.

### GeoSPARQL

`geo-epsg` covers part of EPSG; server CLI lacks `--geo-grids DIR`. GML solids, 3D constructions, exact curves, intersection-splitting line unions, and [Jena-compatible geometry mode](../COMPARISON.md#geosparql) are unsupported.

## Roadmap

The [roadmap](../ROADMAP.md) tracks [text](../specs/F03-full-text-search/SPEC.md), [vector](../specs/F04-vector-search.md), [path](../specs/F07-path-search.md), and [GeoSPARQL](../specs/G01-geosparql/SPEC.md).

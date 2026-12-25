---
description: BM25 full-text search, HNSW vector search, hybrid ranking, ontology entity search, path search, graph algorithms and GeoSPARQL 1.1.
---

# Search and graph analysis

Sparkles runs BM25 full-text search, HNSW vector search, hybrid rank fusion, typo-tolerant entity search, weighted path search, graph algorithms, and GeoSPARQL 1.1 inside SPARQL or HTTP. SPARQL operators honor the query snapshot and grants. Text queries read retained commits and `text: true` snapshots, and entity typeahead reads the head or a retained commit.

![Search and graph analysis overview across text, vector, hybrid, spatial, graph, and entity search](../images/search-graph-overview.svg)

## Search

Text, vector, hybrid, path, and graph-algorithm operators execute inside SPARQL so scores and traversals join directly with triple patterns.

### Full-text search

The default `text` feature provides a Tantivy-backed BM25 subset of Jena `text:query` ([full-text search API](../API.md#full-text-search)).

- **Indexing and updates:** indexing stores one document per quad, stages writes immediately, commits on the next search or a 1 s timer, and updates changed documents only during bulk commits.
- **Querying and analyzers:** execution supports bound variables, join-pushed candidate subjects, Snowball stemmers, Lucene language analyzers, ICU dictionary segmentation for Thai, and Kuromoji, Nori, and SmartChinese segmenters with `.user.txt` dictionaries. Stemmed results match Fuseki on 1,576 of 1,590 queries across 9 languages, with 14 stop-word-only differences.
- **Online management and history:** index configuration and rebuilds run online, and searches read in-transaction writes, retained commits, and `text: true` snapshots ([snapshot retention API](../API.md#named-snapshots-and-retention)).

The optional [multi-field `text:entity` search](../API.md#multi-field-text-search) ranks subjects with BM25F across named fields in one graph using a separate in-memory index. A restricted view scores both text operators on readable data only, and memory searches exclude inferred graphs before taking top hits when reasoning is disabled.

### Entity search

Ontology entity search serves typo-tolerant typeahead over OWL and RDFS classes, properties, individuals, datatypes, and SKOS concepts, schemes, and collections across HTTP and Python, Node.js, and JVM ontology handles ([ontology API](../API.md#ontology)). Persistent branches warm in the background. Historical reads build a private index, and requesting inferences includes readable materialized facts.

The per-branch index folds case, diacritics, and punctuation across labels, synonyms, short forms, and definitions. It tolerates 1 to 2 Levenshtein edits via prefix-pruning automata, updates incrementally, and enforces grants. On ChEBI lite, [index build](../benchmarks/entity-search/RESULTS.md#index-build-and-memory) takes 1.3 s and p99 [typeahead](../benchmarks/entity-search/RESULTS.md#typeahead-latency) latency is 8.34 ms across 7,800 searches (8.92 ms for 2-typo queries).

### Vector search and embeddings

Sparkles stores dense vectors as RDF literals and pairs exact scoring with memory-mapped filtered HNSW indexes. How does hybrid search combine keyword relevance with semantic similarity in one SPARQL query?

```mermaid
flowchart TD
    text["Full-text BM25<br/>(text:query)"] --> rrf["Reciprocal rank fusion & top-k<br/>(spk:hybridSearch)"]
    vec["Filtered HNSW<br/>(spk:vectorSearch)"] --> rrf
    rrf --> join["SPARQL join"]
```

In the web UI, each hit in Similar, Text search and Recall expands into the reasons it was retrieved, which are its text rank, vector rank or distance, graph filter and fused rank. A hybrid hit missing from one list reads **not ranked**, and a rank the server does not return, such as the component ranks behind `recall`, reads **not reported**.

The `spk:hybridSearch` operator fuses `text:query` and `spk:vectorSearch` results with reciprocal rank fusion and returns the top-k combined matches. The rest of the SPARQL query joins directly against those ranked hits ([hybrid search API](../API.md#hybrid-text-and-vector-search)).

- **Literals and exact scoring:** `spk:vector` and `spk:vectorB64` literals support cosine, dot-product, and Euclidean similarity. Ordering by descending similarity with a limit runs exact search, while `spk:vectorSearch` returns top-k matches.
- **Filtered HNSW indexes:** per-predicate `.spkv` v2 files are memory-mapped and configurable via HTTP or CLI ([vector indexes API](../API.md#vector-indexes)). Quantization defaults to 8-bit scalar (`sq8`) and also supports 32-bit float, 16-bit float, binary, and product quantization, with exact `f32` rescoring, graph-filtered traversal, and a 32 MiB per-generation cache.
- **Embeddings:** background workers embed changed literals through OpenAI-compatible endpoints or local `embed-local` Candle models (BERT, XLM-RoBERTa, NomicBERT, and Qwen3; [embeddings API](../API.md#embeddings-on-write)).

In `candidates:join` mode on `spk:vectorSearch`, only bound input subjects enter the vector ranking (in hybrid calls, the full-text ranking is not restricted), and each input row receives its compatible hits in rank order. Unbound subjects match any ranked hit. Two identical input rows for a subject with three matching vectors therefore produce six solutions. The row limit applies to those six solutions, and the memory budget covers buffers as they grow.

This example builds local text and 3D vector indexes without an embedding model:

```sh
cat > freight.ttl <<'EOF'
@prefix ex: <http://example.org/> .
ex:shipment ex:title "Cold chain freight" ;
    ex:emb "[0.1, -0.2, 0.3]"^^<urn:x-sparkles:vector> .
ex:alice ex:knows ex:bob .
ex:bob ex:knows ex:dave .
EOF
sparkles load --create --loc ./freight freight.ttl
sparkles index text build --loc ./freight --predicate http://example.org/title
sparkles index vector create --loc ./freight --name emb --predicate http://example.org/emb --dim 3
```

Save the following hybrid query to `hybrid.rq` and run it against the local store:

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

```sh
sparkles query --loc ./freight --query hybrid.rq
```

The UI [embedding map](../visualization/explore-and-query.md#embedding-map) projects vectors to 2D for lasso selection into queries or graphs.

![Embedding map projecting 6,000 freight vectors to 2D with a lasso selection](../images/embedding-map.png)

### Path search

Path search finds one, all, k-shortest (Yen), or length-bounded paths over predicates, all triples, or nested patterns through `SERVICE path:search` ([path search API](../API.md#path-search), [spec outcome](../specs/U09-path-finder.md#outcome)). Unweighted pairs use bidirectional BFS. Weighted RDF 1.2 reifier paths use Dijkstra or Pareto-pruned `(node, length)` search under `path:maxLength` (exact sums within a 2^28 weight ratio), honoring predicate exclusions, degree caps, and grants.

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

Sparkles runs PageRank, personalized PageRank, betweenness, WCC, SCC, label propagation, Louvain, Leiden, node similarity, triangle counting, local clustering, k-core, BFS, SSSP, FastRP, and node2vec across SPARQL, CLI, HTTP, MCP, Python, and Node.js ([graph algorithms API](../API.md#graph-algorithms), [spec outcome](../specs/F14-graph-algorithms.md#outcome)). Execution runs over CSR projections cached in `algo.json` under grants and memory admission, with batched cancellable write-back and UI lenses ([algorithm lenses](../USAGE.md#algorithm-lenses)). The query editor completes algorithm names after `SERVICE algo:` along with valid parameters, outputs, and values.

![Explore algorithm lenses sizing nodes by PageRank and colouring by Leiden communities](../images/explore-algo-lenses.png)

## GeoSPARQL

GeoSPARQL 1.1 and Jena spatial functions run over a Hilbert R-tree under the default `geo` feature.

### Geometry literals and functions

- **Supported encodings and CRSs:** geometry literals accept WKT, GeoJSON, GML 3.2 (arcs densified within 0.1 m), and KML 2.2 across CRS84, CRS84h, EPSG:4326 and 4979, Web Mercator, and 120 UTM zones. Custom proj4 definitions, `geo-epsg`, and NTv2 or NADCON shift grids load via server configuration ([GeoSPARQL API](../API.md#geosparql)).
- **Spatial functions and aggregates:** Sparkles implements all 24 DE-9IM relations, `relate`, hulls, overlays, accessors, `boundingCircle`, `isSimple`, 6 `geof:agg…` aggregates, geodesic WGS 84 distance, area, length, and perimeter, and local-projection buffer ([geometry functions API](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion)).

### Spatial index and queries

- **Hilbert R-tree storage:** spatial indexing is configured via `geo.json`, HTTP, CLI, or server startup. It stores checksummed v4 R-tree and metric columns in `gen-NNNN/geo/` alongside a memory overlay, indexing `wgs84_pos:lat` and `long` by default.
- **Accelerated queries:** the index accelerates Jena spatial functions, `spatial:equals`, spatial `FILTER` expressions, spatial joins, constant and `LATERAL` k-NN sorting, QLever `SERVICE spatialSearch:`, opt-in query rewriting, and bounding-box HTTP reads ([spatial joins API](../API.md#spatial-joins-and-nearest-neighbours)).

Regions with 32 or more vertices persist polygon approximations ([spatial optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations)). Index files memory-map on open, rebuild automatically if damaged, and are skipped by backups and clones. Query plans show `SpatialScan`, `SpatialPf`, `SpatialJoin`, and `SpatialKnn`:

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

- **CLI and environment:** [command-line tools](../USAGE.md#command-line-tools), [CLI reference](../reference/cli.md), and [environment variables](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning).
- **API and internals:** [HTTP API reference](../reference/http-api.md), [full-text search API](../API.md#full-text-search), [spatial and full-text optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations), and [architecture](../ARCHITECTURE.md#derived-data-search-schema-and-inference).

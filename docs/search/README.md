---
description: BM25 full-text search, HNSW vector search, hybrid ranking, ontology entity search, path search, graph algorithms and GeoSPARQL 1.1.
---

# Search and graph analysis

Keyword lookup, semantic similarity, shortest paths, graph analytics, and spatial joins often live in separate engines with inconsistent snapshots and permissions. Sparkles runs all of them inside SPARQL and HTTP over one authorized snapshot. Text queries read retained commits and `text: true` snapshots; entity typeahead reads the head or a retained commit.

```mermaid
flowchart TD
    snap["Authorized snapshot and grants"] --> retrieval
    snap --> graphSpatial
    subgraph retrieval["Retrieval indexes"]
        direction TB
        text["BM25 and BM25F text"]
        ent["Entity typeahead (Levenshtein)"]
        vec["Filtered HNSW index (.spkv v2)"]
        hyb["Hybrid RRF (spk:hybridSearch)"]
        text --> hyb
        vec --> hyb
    end
    retrieval ~~~ graphSpatial
    subgraph graphSpatial["Graph and spatial"]
        direction TB
        path["Path search (SERVICE path:search)"]
        algo["Graph algorithms (SERVICE algo:)"]
        geo["GeoSPARQL Hilbert R-tree"]
    end
```

## Search

Text, vector, hybrid, path, and graph-algorithm operators execute inside SPARQL so scores and traversals join directly with triple patterns.

### Full-text search

The default `text` feature provides a Tantivy-backed BM25 subset of Jena `text:query` ([API](../API.md#full-text-search)).

- **Indexing and updates:** stores one document per quad, stages writes immediately, commits on the next search or a 1 s timer, and updates changed documents only during bulk commits.
- **Analyzers and parity:** supports bound variables, join-pushed subjects, Snowball stemmers, Lucene analyzers, ICU Thai segmentation, and Kuromoji, Nori, and SmartChinese with `.user.txt` dictionaries. Stemmed results match Fuseki on 1,576 of 1,590 queries across 9 languages (14 stop-word-only differences).
- **History and BM25F:** reads in-transaction writes, retained commits, and `text: true` snapshots ([retention API](../API.md#named-snapshots-and-retention)). Optional [multi-field `text:entity`](../API.md#multi-field-text-search) ranks subjects with BM25F in a separate in-memory index. Restricted views score readable data only; memory searches drop inferred graphs before taking top hits when reasoning is off.

### Entity search

Ontology entity search serves typo-tolerant typeahead over OWL, RDFS, and SKOS entities across HTTP and Python, Node.js, and JVM handles ([ontology API](../API.md#ontology)). Persistent branches warm in the background, historical reads build a private index, and `inferences=true` includes readable materialized facts.

The index folds case, diacritics, and punctuation across labels, synonyms, short forms, and definitions, tolerating 1 to 2 Levenshtein edits via prefix-pruning automata with incremental updates and grant checks. On ChEBI lite, [index build](../benchmarks/entity-search/RESULTS.md#index-build-and-memory) takes 1.3 s and p99 [typeahead](../benchmarks/entity-search/RESULTS.md#typeahead-latency) latency is 8.34 ms across 7,800 searches (8.92 ms for 2-typo queries).

### Vector search and embeddings

Sparkles stores dense vectors as RDF literals and pairs exact scoring with memory-mapped filtered HNSW indexes. `spk:hybridSearch` fuses `text:query` and `spk:vectorSearch` hits via reciprocal rank fusion (RRF) inside one SPARQL query ([hybrid API](../API.md#hybrid-text-and-vector-search)).

```mermaid
flowchart TD
    text["Full-text BM25 (text:query)"] --> rrf["Reciprocal rank fusion and top-k"]
    vec["Filtered HNSW (spk:vectorSearch)"] --> rrf
    rrf --> join["SPARQL join"]
```

In the web UI, Similar, Text search, and Recall hits expand to show text rank, vector rank or distance, graph filter, and fused rank. A search that ran without finding the entity reads **not ranked**, and one that did not run reads **not used**. Ranks that an older server or a stored answer leaves out read **not reported**.

- **Exact and HNSW search:** `spk:vector` and `spk:vectorB64` support cosine, dot-product, and Euclidean similarity. Ordering by similarity with a limit runs exact search; `spk:vectorSearch` uses filtered memory-mapped HNSW `.spkv` v2 files ([vector API](../API.md#vector-indexes)). Quantization defaults to 8-bit scalar and accepts 32-bit, 16-bit, binary, and product quantization with exact rescoring and a 32 MiB per-generation cache.
- **Embeddings:** background workers embed changed literals via OpenAI-compatible endpoints or local Candle models (BERT, XLM-RoBERTa, NomicBERT, Qwen3; [embeddings API](../API.md#embeddings-on-write)).

In `candidates:join` mode, only bound input subjects enter vector ranking (hybrid calls leave full-text unrestricted), returning compatible hits per input row in rank order. Two identical input rows with three matching vectors produce six solutions, bounded by row limit and memory pool.

The **Document question answering** preset includes a full-text index on passage quotes (no vectors) without CLI setup. Start the server and open [http://localhost:3030/ui/datasets?demo=docqa-demo](http://localhost:3030/ui/datasets?demo=docqa-demo) (source builds need the optional UI build):

```sh
sparkles serve
```

For local hybrid search without an embedding model, save this Turtle as `freight.ttl`:

```turtle
@prefix ex: <http://example.org/> .
ex:shipment ex:title "Cold chain freight" ;
    ex:emb "[0.1, -0.2, 0.3]"^^<urn:x-sparkles:vector> .
```

Load the file, build both indexes, and run `spk:hybridSearch` ([CLI reference](../reference/cli.md)):

```sh
sparkles load --create --loc ./freight freight.ttl
sparkles index text build --loc ./freight --predicate http://example.org/title
sparkles index vector create --loc ./freight --name emb --predicate http://example.org/emb --dim 3
```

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

`SERVICE path:search` finds one, all, k-shortest (Yen), or length-bounded paths over predicates, all triples, or nested patterns ([path API](../API.md#path-search), [spec outcome](../specs/U09-path-finder.md#outcome)). Unweighted pairs run bidirectional BFS; weighted RDF 1.2 reifiers run Dijkstra or Pareto-pruned search within a 2^28 weight ratio, honoring exclusions, degree caps, and grants.

To try weighted shortest paths in the UI, start `sparkles serve` and open [http://localhost:3030/ui/datasets?demo=geo-demo](http://localhost:3030/ui/datasets?demo=geo-demo) (source builds need the optional UI build).

```sparql
PREFIX path: <urn:x-sparkles:path#>
PREFIX grid: <https://grid.example/>
SELECT ?hop ?from ?to ?totalKm WHERE {
  SERVICE path:search {
    [] path:source grid:sub-east ;
       path:target grid:sub-north ;
       path:predicate grid:feeds ;
       path:weight grid:km ;
       path:algorithm path:shortest ;
       path:edgeIndex ?hop ;
       path:edgeSubject ?from ;
       path:edgeObject ?to ;
       path:cost ?totalKm .
  }
}
ORDER BY ?hop
```

![Explore Paths panel showing three shortest foaf:knows paths](../images/path-finder.png)

### Graph algorithms

Sparkles runs PageRank, personalized PageRank, betweenness, WCC, SCC, label propagation, Louvain, Leiden, node similarity, triangle counting, local clustering, k-core, BFS, SSSP, FastRP, and node2vec across SPARQL, CLI, HTTP, MCP, Python, and Node.js ([algorithms API](../API.md#graph-algorithms), [spec outcome](../specs/F14-graph-algorithms.md#outcome)). Runs use cached CSR projections (`algo.json`) under grants and memory admission, with cancellable batched write-back, editor completion after `SERVICE algo:`, and UI [algorithm lenses](../USAGE.md#algorithm-lenses).

A [projection export](../USAGE.md#projection-export) streams the nodes and edges of a projection as Arrow tables over HTTP, from the CLI and in Rust and Python. It is pinned to a commit and filtered by the caller's grants, and its metadata records the direction, aggregation and weights. Python helpers register the tables in DuckDB and write them to Parquet.

![Explore algorithm lenses sizing nodes by PageRank and colouring by Leiden communities](../images/explore-algo-lenses.png)

## GeoSPARQL

GeoSPARQL 1.1 and Jena spatial functions run over a Hilbert R-tree under the default `geo` feature.

- **Encodings and CRSs:** accepts WKT, GeoJSON, GML 3.2 (arcs densified within 0.1 m), and KML 2.2 across CRS84, CRS84h, EPSG:4326 and 4979, Web Mercator, and 120 UTM zones. Custom proj4 definitions, `geo-epsg`, and operator-supplied NTv2 or NADCON shift grids load via server config ([GeoSPARQL API](../API.md#geosparql)).
- **Functions and aggregates:** implements all 24 DE-9IM relations, `relate`, hulls, overlays, accessors, `boundingCircle`, `isSimple`, six aggregate functions, geodesic WGS 84 metrics, and local-projection buffers ([functions API](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion)).
- **Hilbert R-tree storage:** checksummed v4 R-tree and metric columns live in `gen-NNNN/geo/` with a memory overlay (`wgs84_pos:lat` and `long` default). Regions with 32+ vertices store polygon approximations ([optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations)). Files memory-map on open, rebuild if damaged, and are skipped by backups and clones.
- **Accelerated queries:** accelerates Jena spatial functions, `spatial:equals`, spatial filters, spatial joins, k-NN sorting, QLever `SERVICE spatialSearch:`, opt-in rewriting, and bounding-box HTTP reads ([spatial joins API](../API.md#spatial-joins-and-nearest-neighbours)).

```sparql
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
SELECT ?place ?wkt
WHERE { ?place geo:hasGeometry/geo:asWKT ?wkt . }
ORDER BY geof:metricDistance(?wkt, "POINT(55.2708 25.2048)"^^geo:wktLiteral)
LIMIT 10
```

![World map showing predicate-coloured great-circle arcs from Dubai across six continents](../images/map-arcs.png)

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| Full-text and entity search | Core complete | Facets, synonyms, and suggestions are separate extensions; restricted BM25F builds a private index. |
| Vector and hybrid search | Core complete | Exact and filtered HNSW; rescoring cannot recover missed graph candidates. |
| Paths and graph algorithms | Core complete | Six Graphalytics algorithms match reference examples; larger sets are unrun. |
| GeoSPARQL | Complete | Spatial joins, k-NN, and shift grids; omits GML solids, 3D, and exact curves. |

- **Text and vector tradeoffs:** Thai ICU segmentation can differ from Java's dictionary. Large common offsets can erase differences in half precision, falling back to `f32`.
- **Path and algorithm bounds:** unbounded multi-target paths and cycle-closing Yen spurs run one-sided, weight ratios above 2^28 can hide ties, and weighted betweenness needs finite positive weights. Sparkles omits openCypher. Node.js and the JVM have no projection export call ([item 1794](../ROADMAP-DETAILS.md#tier-5-backlog)).
- **Spatial limits:** `geo-epsg` covers part of EPSG. Sparkles omits intersection-splitting line unions and [Jena-compatible geometry mode](../COMPARISON.md#geosparql).
- **References:** [CLI reference](../reference/cli.md), [HTTP API](../reference/http-api.md), [environment variables](../ENVIRONMENT.md#storage-query-execution-search-and-reasoning), and [architecture](../ARCHITECTURE.md#derived-data-search-schema-and-inference).

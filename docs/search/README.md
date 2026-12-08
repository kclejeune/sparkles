---
description: BM25 full-text search, HNSW vector search, hybrid ranking, ontology entity search, path search, graph algorithms and GeoSPARQL 1.1.
---

# Search and graph analysis

Data, search, ML, and geospatial workloads run BM25 full-text search, quantized HNSW vector search with embeddings on write, `spk:hybridSearch` reciprocal rank fusion, typo-tolerant ontology entity search, shortest and weighted paths, PageRank, Leiden communities, node similarity, FastRP embeddings, and OGC GeoSPARQL 1.1 queries directly inside SPARQL or dedicated HTTP endpoints. Keeping text, vector, spatial, and graph analytics inside one engine removes external index synchronization pipelines while enforcing MVCC snapshots and caller access grants on every hit. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

| Section | Topics |
|---|---|
| [Search](#search) | Full-text BM25, ontology typeahead search, vector indexes, embeddings on write, path search, and graph algorithms. |
| [GeoSPARQL](#geosparql) | WKT, GeoJSON, GML, and KML literals, CRSs, topological and metric functions, R-tree indexes, spatial joins, and nearest-neighbour queries. |
| [Configuration and usage](#configuration-and-usage) | Links to HTTP API endpoints and index settings. |
| [Known gaps](#known-gaps) | Analyzer, quantization, path, Graphalytics, and CRS or geometry limits. |

Specialized indexes and in-memory projections read from the same MVCC snapshot as the quad store and fuse back into SPARQL execution or dedicated HTTP responses under caller access controls.

```mermaid
flowchart LR
    store["RDF Store (MVCC Snapshot)"] --> bm25["BM25 Full-Text (Tantivy)"]
    store --> hnsw["HNSW Vector Index"]
    store --> geo["GeoSPARQL Spatial R-Tree"]
    store --> csr["CSR Graph Projection"]
    bm25 --> fusion["RRF and SPARQL Service Fusion"]
    hnsw --> fusion
    geo --> fusion
    csr --> fusion
    fusion --> out["Caller-Filtered SPARQL and HTTP Results"]
```

## Search

Full-text, vector, hybrid, path, and graph-algorithm operators execute inside SPARQL queries and join with surrounding patterns. Entity search provides typeahead lookup for ontology browsers and editors.

### Full-text search

Full-text search implements a BM25 subset of Jena's `text:query` backed by Tantivy ([API.md](../API.md#full-text-search)). It requires the `text` cargo feature, which is enabled in standard server builds.

| Area | Behavior |
|---|---|
| Indexing and lazy commits | Indexes each quad as one document. Writes stage documents immediately and commit on the next search or a 1-second timer so write bursts share flushes while snapshots see exact committed results. |
| Querying and joins | Returns the top `k` hits within a graph. Query strings can come from bound SPARQL variables, and surrounding joins can push candidate subjects into the search. |
| Language analyzers | Uses Tantivy Snowball stemmers and stop-word lists by default for `lang:` queries, plus 29 optional Lucene-compatible analyzers and dictionary-based CJK segmenters (`ja-dict`, `ja-dict-normal`, `ja-dict-extended`, `zh-dict`, `ko-dict`). |
| Online configuration | `PUT /$/text/{ds}` enables or reconfigures a live dataset while writes continue, serving the existing configuration until replacement finishes and returning `503` during a first build. |
| Transaction and historical search | Sees earlier changes inside the same write transaction, searches retained live-generation commits within budget, and preserves per-snapshot indexes across compaction when created with `text: true` ([Named snapshots and retention](../API.md#named-snapshots-and-retention)). |

Bulk commits update only changed documents, and `POST /$/text/{ds}/rebuild` rebuilds online while writes proceed. Background checkpoints synchronize only new segment files across multiple threads and acquire the writer lock only for a short final pass when steady writes race them. Persistent datasets resume interrupted `PUT /$/text/{ds}` configurations on open, preserve the active index if a replacement fails before publication, and use solo commits during a configuration build ([roadmap item 1345](../ROADMAP.md#performance-follow-ups)).

The 29 optional Lucene-compatible analyzers cover 28 languages plus CJK (English, French, Spanish, Italian, Portuguese, German, Dutch, Russian, Swedish, CJK, Arabic, Armenian, Basque, Bulgarian, Catalan, Czech, Danish, Finnish, Galician, Greek, Hindi, Hungarian, Indonesian, Irish, Latvian, Norwegian, Persian, Romanian, and Turkish) using Lucene's Unicode 12.1 `StandardTokenizer` grammar with language-specific normalizers and stemmers. Across 1,590 stemmed queries in nine languages, 1,576 match Fuseki exactly while the remaining 14 consist solely of stop words. Dictionary analyzers match Lucene Kuromoji across normal, search, and extended modes, Lucene Nori, and Lucene SmartChineseAnalyzer, accepting legacy jieba frequency dictionaries for `zh-dict` and optional UTF-8 `<base>.user.txt` sidecar user dictionaries for Japanese and Korean.

### Entity search

`GET /$/ontology/{ds}/search` and the Python, Node.js, and JVM ontology handles provide typo-tolerant entity search over OWL and RDFS classes, properties, individuals, datatypes, and SKOS concepts, schemes, and collections ([API.md](../API.md#ontology)).

| Aspect | Behavior |
|---|---|
| Matching and fuzzy tolerance | Indexes labels, synonyms (SKOS, SKOS-XL, `oboInOwl`), short forms (`oboInOwl:id`, `skos:notation`, prefixed and local names), and definitions across all languages with folded case, diacritics, and punctuation. |
| Deterministic ranking | Ranks hits in tiers from exact labels to label prefixes, synonyms and short forms, label or synonym words, fuzzy matches, and definition words, breaking ties by edits, non-deprecated status, language preference, length, text, and IRI. |
| Per-branch index and grants | Builds lazily per branch on first search and updates incrementally from commits, rebuilding only on large jumps, rollbacks, missing change records, or restart. Every matched value is checked against caller graph and triple grants. |

Queries match exact strings, prefixes, and word prefixes, tolerating 1 edit (including transpositions) from 3 characters and 2 edits from 6 characters (4 and 8 for partial words being typed) using Levenshtein automata that prune distant prefix runs. On ChEBI lite (238,190 entities), the index uses ~233 MiB (~292 MiB RSS), builds in 1.3 s, and answers typeahead queries within 8.3 ms at p99 ([entity search benchmark](../benchmarks/entity-search/README.md)).

### Vector search and embeddings

| Capability | Behavior and interfaces |
|---|---|
| Literals and similarity | Stores vectors as `spk:vector` or compact base64 `spk:vectorB64` literals and compares them with `spk:cosine`, `spk:dot`, and `spk:euclidean`. |
| SPARQL search | `spk:vectorSearch` returns the top `k` matches in the active graph from a literal, entity, bound variable, or query text with `ef:`, `exact:true`, `distinct:subject`, and `candidates:join`. Single-pattern `ORDER BY DESC(spk:cosine(?v, C)) LIMIT k` runs as exact vector search. |
| HNSW indexes | Configured via `vector.json`, `/$/vector/{ds}/{name}`, or `sparkles index vector`, packing one predicate's vectors into a memory-mapped `.spkv` v2 HNSW generation file with quantized traversal (`sq8`, `f32`, `f16`, `bq`, `pq`) and filtered graph search ([API.md](../API.md#vector-indexes)). |
| Embeddings on write | Automatically embeds literals selected by predicate, language, class, or `SELECT` query through OpenAI-compatible endpoints (OpenAI, Ollama, vLLM) or the built-in `embed-local` Candle runtime ([API.md](../API.md#embeddings-on-write), [F12](../specs/F12-local-embeddings.md)). |
| Hybrid search | `spk:hybridSearch` fuses `text:query` and `spk:vectorSearch` via reciprocal rank fusion, returning fused scores alongside both ranks ([API.md](../API.md#hybrid-text-and-vector-search)). MCP memory tools reuse `sparkles::rank::fuse_rrf` and `text:query`. |

New vectors insert incrementally after commits and carry across compactions without full rebuilds. Queries overlay pending and deleted vectors exactly, while historical commits run exact search.

HNSW traversal quantizes candidate distances using 8-bit scalar quantization (`sq8`) by default, and `PUT /$/vector/{ds}/{name}` also supports full-precision `f32`, half-precision `f16`, 1-bit binary quantization (`bq`), and product quantization (`pq`), persisting `f16`, `bq`, and `pq` tables in `.spkv` format version 2 while rescoring every returned candidate with the exact `f32` kernel so final scores and ordering stay exact. Scoped graph searches run filtered HNSW traversal using `NodeMask` bitmasks and a per-generation LRU `MembershipCache` of frozen base-node graph memberships overlaid with snapshot deletions and live inserts. Each generation also owns a memory-bounded LRU `VectorResultCache` (32 MiB by default) that caches repeated unrestricted searches keyed on snapshot, commit, build, configuration, live revision, query, and filter scope, invalidating automatically on generation swaps and bypassing triple-masked snapshots.

The built-in `embed-local` runtime supports BERT, XLM-RoBERTa, NomicBERT, and Qwen3 models, loading hash-verified snapshots lazily (`sparkles models pull` or Nix) on a low-priority pool and unloading when idle. Background workers embed changed text, drop vectors for deleted literals, split long text into overlapping chunks, enforce request and token rate limits, and catch up after restarts or bulk loads without re-sending unchanged text. Remote API keys come from operator secrets, and Prometheus metrics track requests, errors, backlog, and lag.

```sparql
PREFIX spk: <urn:x-sparkles:>
SELECT ?doc ?score ?textRank ?vecRank
WHERE {
  (?doc ?score ?textRank ?vecRank) spk:hybridSearch (
    "cold-chain freight"
    "cold-chain freight"
    10
  ) .
}
```

![Embedding map projecting 6,000 64-dimensional freight shipment vectors to 2D by cargo class, with a lasso selecting 1,171 shipments for Use in query or Open as graph](../images/embedding-map.png)

### Path search

`SERVICE path:search` returns one shortest path per pair, all shortest paths, `k` shortest paths via Yen's algorithm, or all paths up to a maximum length, emitting one solution row per edge or per path ([API.md](../API.md#path-search), [U09](../specs/U09-path-finder.md#outcome)).

| Aspect | Behavior |
|---|---|
| Edge sources and bindings | Reads selected predicates (forward, backward, or undirected), all triples, or a nested graph pattern. Each edge can bind as an RDF 1.2 triple term, and endpoints can be constants or join variables. |
| Traversal algorithms | Uses bidirectional BFS over PSO and POS for unweighted single pairs and one-ended BFS for multiple or unbound ends. Weighted paths on RDF 1.2 reifiers run bidirectional or one-ended Dijkstra, switching to Pareto-pruned `(node, length)` search under `path:maxLength`. |
| Pruning and visibility | `path:excludePredicate` omits predicates such as `rdf:type`, `path:maxDegree` avoids high-degree hubs, and all traversals exclude triples hidden from the caller. |

With `path:maxLength`, weighted single-pair `path:shortest` and Yen's weighted spurs run bidirectional Pareto-pruned search that discards labels dominated in both cost and length, falling back to source-order bounded search when wide weights or overflow could affect ranking. Unbound ends in weighted `path:shortest` with `path:maxLength` run one-ended Pareto-pruned search, while weighted `path:allShortest` with `path:maxLength` requires both ends bound because it enumerates tied short paths through Yen's algorithm. Ties between weighted paths compare exact sums while edge weights stay within a factor of 2²⁸.

```sparql
PREFIX path: <urn:x-sparkles:path:>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?pathIndex ?edge ?step
WHERE {
  SERVICE path:search {
    path:source <http://example.org/person/freya> ;
    path:target <http://example.org/person/lukas> ;
    path:predicate foaf:knows ;
    path:mode path:allShortest ;
    path:edge ?edge ;
    path:pathIndex ?pathIndex ;
    path:step ?step .
  }
}
```

![Resource explorer with the Paths panel listing three shortest foaf:knows paths from Freya Lindqvist to Lukáš Novák across ten people, drawn with numbered edge overlays](../images/path-finder.png)

### Graph algorithms

Graph algorithms run through `SERVICE algo:<name>`, `sparkles algo`, `POST /$/algo/{ds}/run`, MCP `graph_algorithm`, and Python or Node.js bindings ([API.md](../API.md#graph-algorithms), [F14](../specs/F14-graph-algorithms.md#outcome)).

| Aspect | Behavior |
|---|---|
| Supported algorithms | Provides PageRank, personalized PageRank, betweenness centrality, weakly and strongly connected components, label propagation, Louvain and Leiden community detection (with hierarchy levels), node similarity, triangle counting, local clustering coefficient, k-core, BFS, single-source shortest paths (SSSP), and FastRP and node2vec embeddings. |
| Projections and visibility | Runs over a CSR projection built from predicates, directions, classes, reifier weights, or a nested pattern. Named projections in `algo.json` cache per committed view, reuse across unrelated commits when no read edge changes, and enforce caller grants. |
| Write-back and controls | Writes results or embeddings back in batched commits with a run record as a cancellable task (replacing counters only in the target graph), enforcing Query and Update grants, rate limits, memory-pool admission, and shared thread-pool workspace limits. |

Under `GRAPH ?g`, each graph executes on its own edges. PageRank requires finite non-negative weights (treating zero-out-weight nodes as dangling, finite in `f32`), and Graphalytics clustering defaults to forward edges. All runs reserve workspace memory before growing and poll cancellation and deadlines in long loops.

In the web UI, algorithm lenses compute centrality and community metrics over the active graph and map scores and communities onto node sizes and colours ([Algorithm lenses](../USAGE.md#algorithm-lenses)).

![The resource explorer with algorithm lenses sizing nodes by PageRank and colouring them by Leiden communities beside a score and community-size legend](../images/explore-algo-lenses.png)

## GeoSPARQL

GeoSPARQL 1.1 and Apache Jena spatial functions run over an exact per-dataset spatial index. Spatial support requires the `geo` cargo feature, which is enabled in standard server builds.

### Geometry literals and functions

| Area | Support |
|---|---|
| Serializations | Supports `geo:wktLiteral`, `geo:geoJSONLiteral`, `geo:gmlLiteral` (GML 3.2 Simple Features levels 0 and 1, with `gml:Arc`, `gml:ArcString`, and `gml:Circle` densified within 0.1 m and emitting `geo-gml-linearized`), and `geo:kmlLiteral` (KML 2.2), including Z/M dimensions, `EMPTY`, byte-offset errors, `asGML`, and `asKML` ([API.md](../API.md#geosparql)). |
| Coordinate reference systems | Includes CRS84, CRS84h, EPSG:4326 and EPSG:4979 (latitude-first), Web Mercator, and all 120 UTM zones via Krüger's series with OGC, QUDT, and EPSG units. `--geo-crs` loads proj4 definitions and `geo-epsg` resolves projected and non-WGS 84 geographic EPSG codes. |
| Functions and aggregates | Implements all 24 DE-9IM topological relations, `relate`, `convexHull`, `envelope`, `boundary`, `centroid`, overlays, accessors, `boundingCircle`, `concaveHull`, `isSimple`, and all six `geof:agg…` aggregates ([API.md](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion)). |

Authority-defined exact Helmert shifts run without approximation warnings, while grid-superseded legacy national datums emit `geo-crs-approximate` until operator-supplied NTv2 (`.gsb`) or NADCON (`.las`/`.los`, `.lla`) shift grids are loaded into the CRS registry. Definitions whose required shift grids are absent are refused by name.

`distance` computes WGS 84 geodesic distance by default, spherical haversine when configured in `geo.json`, and Euclidean distance on projected CRSs. `buffer` constructs metric buffers through a local projection, and `area`, `length`, and `perimeter` are geodesic. Overlay vertex restoration lazily builds a 2D merge-sort range tree past the linear scan threshold, retaining `O(N log N)` coordinate storage (~28 MB at 262k vertices) in exchange for worst-case `O(log² N)` snap queries. A new `geo.json` sets `"wgs84": true` to index W3C Basic Geo `wgs84_pos:lat` and `long` pairs as points, which `"wgs84": false` or `--no-wgs84` disables.

### Spatial index and queries

| Mechanism | Behavior |
|---|---|
| Packed Hilbert R-tree | Configured via `geo.json`, `/$/geo/{ds}`, `sparkles index geo`, or `serve --geo`. Stores a packed Hilbert R-tree (`SlotCert` certificates in `rtree.spkg`) and geometry column (precomputed SI metrics in `column.spkg`) in checksummed v4 `gen-NNNN/geo/` files, plus a committed-write overlay bounded by `--geo-mb`. |
| Indexed functions, joins, and k-NN | Executes Jena `spatial:` (`nearby`, `withinCircle`, `withinBox`, `intersectBox`, cardinal directions, `…Geom`), 15 `spatialF:` filter functions, `spatial:equals`, spatial `FILTER`s, spatial joins, constant-geometry k-NN `ORDER BY`, `LATERAL` per-row k-NN, and QLever `SERVICE spatialSearch:` over the index ([API.md](../API.md#spatial-joins-and-nearest-neighbours)). |
| Query rewrite, RDFS, and GeoJSON | Opt-in `queryRewrite` rewrites the 24 topological properties and four `geo:hasMetric…` properties (`Area`, `Length`, `PerimeterLength`, `Size`) with asserted metric values taking precedence ([API.md](../API.md#query-rewrite-spatialequals-and-rdfs-entailment)). `GET /{ds}/geo?bbox=…` returns simplified CRS84 GeoJSON tiles and `POST /$/geo/convert` converts geometry literals. |

Indexed regions of 32 or more vertices store persisted approximations (a cell grid, a conservative simplified outer ring of at most 64 vertices, and up to eight maximal disjoint interior rectangles) that skip exact tests and report `approxSkipped` in plan counters. Unknown on-disk format versions are refused cleanly. Rows added after the overlay was built live in a persistent append-only vector shared across snapshots whose budget counts the rows rather than chunk buffers and branches ([X16](../specs/X16-storage-consolidation/SPEC.md#item-1152-outcome)). Files map directly on open without re-parsing literals, rebuild automatically if damaged, parse only new literals across compactions and bulk loads, and are excluded from backups and clones.

Constant-geometry `ORDER BY geof:metricDistance(?w, C) LIMIT k` runs as an indexed nearest-neighbour search, and per-row `LATERAL` subqueries with `ORDER BY geof:metricDistance(?a, ?b) LIMIT k` run as parallel per-row k-NN joins over a packed right-side R-tree. QLever's `SERVICE spatialSearch:` syntax (`left`, `right`, `numNearestNeighbors`, `maxDistance` in metres, `bindDistance`, `distanceUnit`, `joinType`, `payload`, `algorithm`) translates directly into spatial join, scan, or per-row k-NN plans before remote `SERVICE` dispatch, binding distances in metres for `libspatialjoin` and kilometres for `s2` and `baseline` unless `distanceUnit` overrides it, accepting outer-bound `right` variables on range and topological joins, and rejecting unknown options with `400`. `EXPLAIN` reports `SpatialScan`, `SpatialPf`, `SpatialJoin`, and `SpatialKnn` and warns when a query misses a spatial plan. Running `infer --vocab geosparql` derives GeoSPARQL, SF, and GML class hierarchies and types geometries from their serialization literals, and `infer --geo-default-geometry` materializes default geometries.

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

| Topic | Reference |
|---|---|
| Local index and dictionary commands | [Command-line tools](../USAGE.md#command-line-tools) |
| Full-text and ontology entity search | [Full-text search](../API.md#full-text-search), [Ontology](../API.md#ontology) |
| Vector indexes, embeddings on write, and hybrid search | [Vector indexes](../API.md#vector-indexes), [Embeddings on write](../API.md#embeddings-on-write), [Model providers](../API.md#model-providers), [Hybrid search](../API.md#hybrid-text-and-vector-search) |
| Spatial and full-text optimizations | [Spatial and full-text optimizations](../internals/OPTIMIZATIONS.md#spatial-and-full-text-optimizations) |
| Path search and graph algorithms | [Path search](../API.md#path-search), [Graph algorithms](../API.md#graph-algorithms) |
| GeoSPARQL functions, joins, and query rewrite | [GeoSPARQL](../API.md#geosparql), [Hulls and aggregates](../API.md#hulls-aggregates-jena-filter-functions-utm-and-conversion), [Spatial joins and k-NN](../API.md#spatial-joins-and-nearest-neighbours), [Query rewrite](../API.md#query-rewrite-spatialequals-and-rdfs-entailment) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Search and graph algorithms

The ontology entity search index lives in memory only and builds lazily on the first search per branch after startup (roadmap [item 657](../ROADMAP.md)). It queries branch heads only, refusing `at` and `inferences` (roadmap [item 658](../ROADMAP.md)). Tokenization splits on spaces, punctuation, camel case, and digits, so unspaced scripts match only as whole texts or prefixes (roadmap [item 659](../ROADMAP.md)).

Lucene-compatible full-text analyzers do not cover dictionary-based Thai (`ThaiAnalyzer`), and `sparkles config import fuseki` and `sparkles serve --fuseki-config` map only the earlier set of language tags (roadmap [item 251](../ROADMAP.md)). The `sparkles index dict` CLI uses jieba (`Layout::Frequency`) for both `fetch zh-dict` and `install zh-dict` rather than Lucene SmartChineseAnalyzer tables and does not install `.user.txt` user dictionaries directly (roadmap [item 250](../ROADMAP.md)). The `sparkles-text` crate implements multi-field entity documents with BM25F scoring and Block-Max WAND, while dataset indexing and SPARQL `text:query` still index single-field quad documents (roadmap [item 35](../ROADMAP.md)).

Vector quantization (`sq8`, `f32`, `f16`, `bq`, and `pq`) and per-generation result caching are available in the core engine and HTTP API, while CLI `--quantization` flags in `sparkles index vector create` and remaining recall or benchmark gates remain open (roadmap [items 34 and 82](../ROADMAP.md)). Incremental HNSW insertion passes scan all rows inserted since the last compaction (roadmap [item 82](../ROADMAP.md)).

In path search, a single source with multiple bound targets runs a unidirectional search instead of bidirectional pairs for unweighted searches or when `path:maxLength` is unset (roadmap [item 491](../ROADMAP.md)). Yen's unbounded weighted spur searches that close cycles through the source run unidirectional Dijkstra (roadmap [item 492](../ROADMAP.md)). Double-double weight sums remain exact only within a factor of 2²⁸ between edge weights (roadmap [item 493](../ROADMAP.md)).

Graphalytics verification covers BFS, WCC, and PageRank on the two small official example graphs via `scripts/graphalytics-reference.py`, without a full driver, large-graph runs, CDLP, LCC, or SSSP checks, or certification. The UI does not autocomplete `algo:` names, write-back uses the ordinary writer without a default deadline, thread admission has no queue ordering, and background view-only runs report phase-level progress only (roadmap [item 8](../ROADMAP.md)). openCypher procedures await the openCypher frontend (roadmap [item 20](../ROADMAP.md)). Weighted betweenness requires strictly positive weights (roadmap [item 79](../ROADMAP.md)) and refuses non-strict `f64` distance increments or non-finite values, with approximate path counts on rounded ties (roadmap [item 80](../ROADMAP.md)).

### GeoSPARQL

EPSG lookup uses a proj4 table (opt-in via the `geo-epsg` library feature) rather than the full EPSG database. Operator-supplied NTv2 and NADCON shift grids load through the `sparkles_geometry::crs::register_grid_dir` API, while the server CLI `--geo-grids DIR` flag awaits server-side exposure (roadmap [item 24](../ROADMAP.md)).

GML solids, 3D constructions, and exact curve arithmetic are outside scope. Constructions produce 2D results and GML arcs are densified into linear segments. Line unions do not split crossing lines at intersections, and Sparkles has no Jena-compatible behavior mode ([COMPARISON.md](../COMPARISON.md#geosparql)).

Catalog term search and OLS4 use the caller-visible catalog data. Item 1470 tracks licence-aware discovery; see [linked-data publishing](../server/README.md#linked-data-publishing).

## Roadmap

Core design specifications for this area are [F03](../specs/F03-full-text-search/SPEC.md), [F04](../specs/F04-vector-search.md), [F07](../specs/F07-path-search.md), [F12](../specs/F12-local-embeddings.md), [F14](../specs/F14-graph-algorithms.md), [G01](../specs/G01-geosparql/SPEC.md), and [U09](../specs/U09-path-finder.md). Entity search measurements live in [docs/benchmarks/entity-search/README.md](../benchmarks/entity-search/README.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) cover items 8, 20, 24, 34, 35, 79, 80, 82, 250, 251, 276, 491–493, 657–659, 1345, and 1470.

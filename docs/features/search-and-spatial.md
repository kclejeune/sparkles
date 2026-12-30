---
description: BM25 full-text search, filtered HNSW vector search, hybrid reciprocal rank fusion, typo-tolerant ontology typeahead, and GeoSPARQL 1.1 spatial indexes.
---

# Text, vector, entity, and spatial search

Keyword search, vector similarity, ontology autocomplete, and spatial joins run inside SPARQL and HTTP over the same authorized snapshot and commit history as structured graph queries.

On an Intel Core i5-13500 workstation, BM25 `text:query` beats Fuseki across all seven queries at 10.5M triples. HNSW cosine search over 100k synthetic clustered 384-d vectors reaches 0.9996 recall@10 at `ef=32` with 0.41 ms mean latency versus 6.23 ms exact mean; means below ~0.7 ms are dominated by client and CPU idle-state noise, so sub-0.7 ms rows do not rank `ef` settings ([full-text results](../benchmarks/full-text/RESULTS.md), [vector results](../benchmarks/vector/RESULTS.md)).

To try full-text quotes or GeoSPARQL maps in the browser, start a server and open `/ui/datasets?demo=docqa-demo` or `/ui/datasets?demo=geo-demo`.

## Text and vector search

Configure text, vector, entity, and spatial indexes on a running server through the admin routes and query them inside SPARQL or dedicated search endpoints:

```http
PUT      /api/v1/datasets/{dataset}/indexes/text
PUT      /api/v1/datasets/{dataset}/indexes/vector/{name}
GET|POST /api/v1/datasets/{dataset}/search/text
GET      /api/v1/datasets/{dataset}/ontology/search
PUT      /api/v1/datasets/{dataset}/indexes/geo
GET      /api/v1/datasets/{dataset}/search/geo
```

Create a full-text index on titles and a 3-dimensional vector index on a live dataset, then fuse both rankings with reciprocal rank fusion (`spk:hybridSearch`) in one SPARQL query:

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/freight/indexes/text \
  -H 'content-type: application/json' \
  -d '{"predicates":["http://example.org/title"]}'

curl -X PUT http://localhost:3030/api/v1/datasets/freight/indexes/vector/emb \
  -H 'content-type: application/json' \
  -d '{"predicate":"http://example.org/emb","dimension":3}'
```

```sparql
PREFIX ex: <http://example.org/>
PREFIX spk: <urn:x-sparkles:>
SELECT ?doc ?score ?textRank ?vecRank WHERE {
  (?doc ?score ?textRank ?vecRank) spk:hybridSearch (
    (ex:title "cold chain" 10)
    (ex:emb "[0.1, -0.2, 0.3]"^^spk:vector 10)
    10
  ) .
}
```

### Full-text search

The Tantivy-backed text engine implements a BM25 subset of Apache Jena `text:query`. Writes stage immediately and commit on the next search or a 1-second timer.

Language support covers Snowball stemmers, Lucene analyzers, ICU Thai segmentation, and Kuromoji, Nori, and SmartChinese with custom dictionaries. Optional multi-field `text:entity` ranks subjects with BM25F, and full-text queries work at retained commits and snapshots pinned with `text: true`.

### Vector search and embeddings

Store dense vectors as `spk:vector` or `spk:vectorB64` literals using cosine, dot-product, or Euclidean distance. Ordering by similarity with `LIMIT` runs exact scoring, while `spk:vectorSearch` queries memory-mapped filtered HNSW indexes with 8-bit scalar quantization and exact rescoring by default.

Background embedding workers embed changed text literals via OpenAI-compatible endpoints or local Candle models (BERT, XLM-RoBERTa, NomicBERT, Qwen3). In `/ui/similar/map`, Sparkles projects vector indexes to 2D via PCA or force layout so analysts can lasso clusters into SPARQL queries or Explore graphs.

![Embedding map projecting 6,000 freight shipment vectors to 2D with lasso selection](../images/embedding-map.png)

## Ontology entity typeahead

Ontology entity search provides interactive typeahead over OWL, RDFS, and SKOS classes, properties, and individuals via the ontology search route and the Python, Node.js, and JVM bindings.

The index folds case, diacritics, and punctuation across labels, synonyms, short forms, and definitions, tolerating 1 to 2 Levenshtein edits via prefix-pruning automata. Updates run incrementally under caller grant checks, persistent branches warm in the background, and `inferences=true` includes readable materialized facts.

## GeoSPARQL and spatial maps

GeoSPARQL 1.1 and Jena spatial functions run over a checksummed Hilbert R-tree with a live memory overlay. The index reads `wgs84_pos:lat` and `long` by default alongside WKT, GeoJSON, GML 3.2, and KML 2.2 literals.

Supported coordinate reference systems cover CRS84, CRS84h, EPSG:4326, EPSG:4979, Web Mercator, 120 UTM zones, custom proj4 definitions, and operator-supplied NTv2 or NADCON shift grids.

The R-tree indexes geometry bounds and accelerates exact evaluation of all 24 DE-9IM topological relations, geodesic WGS 84 distance calculations, spatial joins, bounding-box HTTP reads via the geo features route, and nearest-neighbour sorting:

```sparql
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
SELECT ?place ?wkt
WHERE { ?place geo:hasGeometry/geo:asWKT ?wkt . }
ORDER BY geof:metricDistance(?wkt, "POINT(55.2708 25.2048)"^^geo:wktLiteral)
LIMIT 10
```

Query results containing geometries open an offline MapLibre **Map** tab, and Explore (`Shift+M`) plots located relationships as predicate-coloured great-circle arcs.

![World map showing predicate-coloured great-circle arcs from Dubai across six continents](../images/map-arcs.png)

## Tradeoffs and limits

- **Vector rescoring:** exact rescoring refines candidates returned by the HNSW graph, so it cannot recover candidates missed during graph traversal; large common offsets can reduce half-precision accuracy and trigger fallback to 32-bit floats.
- **Full-text boundaries:** facets, synonyms, and spelling suggestions are separate extensions; restricted BM25F builds a private per-caller index, and Thai ICU segmentation can differ from Java's dictionary.
- **GeoSPARQL scope:** Sparkles omits GML solids, 3D geometries, exact curved geometries, intersection-splitting line unions, and Jena-compatible geometry mode; R-tree files are skipped by backups and rebuilt automatically on open if missing.

## Reference

- **HTTP API and CLI:** [HTTP and protocol API](../reference/http-api.md) and [CLI reference](../reference/cli.md) document analyzer lists, quantization options, embedding workers, and CRS shift-grid configuration.
- **Browser workspaces:** [Query, explore, and analytics](ui-query-and-explore.md) covers spatial maps, arcs, and embedding projections in `/ui/`.
- **Standards and limits:** [Standards and compatibility](../CAPABILITIES.md) covers GeoSPARQL conformance; [Limits and tradeoffs](../reference/limits.md) lists all index caps.

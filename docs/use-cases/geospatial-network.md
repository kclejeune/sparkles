---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial asset and network analytics

Infrastructure operations such as power grids, fiber backbones, and freight corridors depend on both physical location and network topology. Sparkles indexes WKT, GeoJSON, GML, and KML geometries in a Hilbert R-tree alongside RDF 1.2 edge weights, answering spatial nearest-neighbor lookups and weighted shortest-path routing in one SPARQL query.

## Failure modes in conventional stores

Splitting spatial coordinates into a GIS database while storing connectivity in a separate graph engine or application cache creates operational blind spots.

- **Proximity without topology:** a spatial table finds the closest substation in straight-line meters yet cannot trace feeder paths to a reserve station.
- **Cross-system drift:** updating a damaged line in one store while a second system keeps stale coordinates yields invalid dispatch routes.
- **Unweighted hops:** plain property paths count edges without honoring cable length or latency, missing cheaper multi-hop trunks.
- **Glue-code joins:** copying nearest IDs from GIS into a separate graph library breaks single-commit consistency and adds extra round trips.

## Combined spatial indexing and path search

Sparkles indexes `geo:wktLiteral` (plus GeoJSON, GML, and KML) geometries in a Hilbert R-tree and stores numeric edge weights on RDF 1.2 triple annotations, which `SERVICE path:search` reads with Dijkstra or Yen's k-shortest algorithm.

How does a single query move from an outage coordinate to the shortest weighted rerouting path?

```mermaid
flowchart LR
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN (Hilbert R-tree)"]
    knn --> start["Nearest substation"]
    start --> route["SERVICE path:search (Dijkstra over grid:km)"]
    route --> reserve["Reserve station + total km"]
```

Both operators execute inside one SPARQL snapshot, so spatial filters and weighted routes always observe the exact same network commit.

## Worked example

The following synthetic power-grid dataset models four substations with WGS 84 coordinates and directed feeder cables annotated with distances in kilometers. Every command runs locally against `sparkles`.

### Locating nearest assets with GeoSPARQL

Load the substation network and build the local Hilbert R-tree spatial index.

```sh
cat > grid.ttl <<'EOF'
@prefix grid: <https://grid.example/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

grid:sub-north a grid:Substation ;
    rdfs:label "North Substation" ;
    grid:role "distribution" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.4194 37.7749)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-bay {| grid:km 4.2 |} ,
               grid:sub-west {| grid:km 5.1 |} .

grid:sub-bay a grid:Substation ;
    rdfs:label "Bay Switching Station" ;
    grid:role "switching" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.3890 37.7890)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-east {| grid:km 11.8 |} .

grid:sub-west a grid:Substation ;
    rdfs:label "West Substation" ;
    grid:role "distribution" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.4650 37.7680)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-east {| grid:km 19.4 |} .

grid:sub-east a grid:Substation ;
    rdfs:label "East Reserve Station" ;
    grid:role "reserve" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.2712 37.8044)"^^geo:wktLiteral ] .
EOF

sparkles load --create --loc ./grid grid.ttl
sparkles index geo build --loc ./grid
```

Find the three closest substations to a reported outage coordinate using geodesic WGS 84 distance (`geof:metricDistance`).

```sparql
PREFIX grid: <https://grid.example/>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?station ?label ?meters WHERE {
  ?station a grid:Substation ;
           rdfs:label ?label ;
           geo:hasGeometry/geo:asWKT ?wkt .
  BIND(geof:metricDistance(?wkt, "POINT(-122.4150 37.7780)"^^geo:wktLiteral) AS ?meters)
}
ORDER BY ?meters
LIMIT 3
```

The query ranks the substations in meters from the outage point (double values rounded to one decimal place):

```text
?station                         ?label                  ?meters
<https://grid.example/sub-north> "North Substation"      518.3
<https://grid.example/sub-bay>   "Bay Switching Station" 2595.4
<https://grid.example/sub-west>  "West Substation"       4542.8
```

### Routing from the nearest substation to reserve power

Combine the spatial nearest-neighbor subquery with `SERVICE path:search` in one query to compute the shortest weighted feeder path from the closest substation to any station with role `"reserve"`.

```sparql
PREFIX grid: <https://grid.example/>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX path: <urn:x-sparkles:path#>

SELECT ?start ?edge ?from ?to ?totalKm WHERE {
  {
    SELECT ?start WHERE {
      ?start a grid:Substation ;
             geo:hasGeometry/geo:asWKT ?wkt .
    }
    ORDER BY geof:metricDistance(?wkt, "POINT(-122.4150 37.7780)"^^geo:wktLiteral)
    LIMIT 1
  }
  ?reserve a grid:Substation ; grid:role "reserve" .
  SERVICE path:search {
    [] path:source ?start ;
       path:target ?reserve ;
       path:predicate grid:feeds ;
       path:weight grid:km ;
       path:algorithm path:shortest ;
       path:edgeIndex ?edge ;
       path:edgeSubject ?from ;
       path:edgeObject ?to ;
       path:cost ?totalKm .
  }
}
ORDER BY ?edge
```

Both routes take two hops, so an unweighted search could choose either one. Reading `grid:km` from the RDF 1.2 annotations selects the 16.0 km route through `sub-bay` instead of the 24.5 km route through `sub-west`:

```text
?start                           ?edge ?from                            ?to                             ?totalKm
<https://grid.example/sub-north> 0     <https://grid.example/sub-north> <https://grid.example/sub-bay>  16.0
<https://grid.example/sub-north> 1     <https://grid.example/sub-bay>   <https://grid.example/sub-east> 16.0
```

## Visualization, graph algorithms, and limits

Query and Explore plot spatial assets on an offline MapLibre GL JS basemap and draw predicate-colored great-circle arcs across connected links.

![Map tab rendering located links as predicate-colored great-circle arcs](../images/map-arcs.png)

- **Coordinate systems:** Sparkles supports CRS84, EPSG:4326, EPSG:4979, Web Mercator, 120 UTM zones, `--geo-crs` proj4 files, and NTv2 or NADCON shift grids.
- **Choke-point analysis:** `SERVICE algo:betweenness` and `algo:wcc` flag single-point-of-failure switching stations and disconnected islands over the same feeder predicates.
- **Operational limits:** `path:weight` requires non-negative numbers and guarantees exact sum ties within a 2^28 weight ratio. Always name `path:predicate` so path search skips non-network triples; spatial index files skip backups and rebuild automatically on open.

## Related guides

- [GeoSPARQL](../search/README.md#geosparql) covers geometry literals, DE-9IM relations, coordinate systems, and Hilbert R-tree configuration.
- [Path search](../search/README.md#path-search) documents shortest, `kShortest`, weighted Dijkstra, and length-bounded modes.
- [Graph analysis](../guides/analyze.md) explains how to choose between property paths, path search, and graph algorithms.
- [Maps](../visualization/explore-and-query.md#maps) covers the Map tab, custom basemaps, and great-circle arcs.
- [GeoSPARQL benchmarks](../benchmarks/spatial/README.md) report measured spatial scan, join, and k-NN latencies.

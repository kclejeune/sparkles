---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial asset and network analytics

During a power outage or fiber cut, dispatching crews to the physically closest station delays restoration if that station sits on an isolated feeder with no path to reserve capacity. Sparkles indexes spatial geometries alongside weighted network edges in one versioned graph, answering proximity lookups and shortest weighted routes in a single SPARQL query.

## Topology gaps in split GIS and graph stores

Splitting spatial coordinates into a GIS database while storing connectivity in a separate graph engine or application cache creates operational blind spots.

- **Proximity without topology:** a spatial table finds the closest substation in straight-line meters yet cannot trace which reserve station feeds it.
- **Cross-system drift:** updating a damaged line in one store while a second system keeps stale coordinates yields invalid dispatch routes.
- **Unweighted hops:** plain property paths count edges without honoring cable length or latency, missing cheaper multi-hop trunks.
- **Glue-code joins:** copying nearest IDs from GIS into a separate graph library breaks single-commit consistency and adds extra round trips.

## Spatial indexing and weighted path search

Sparkles stores coordinates as `geo:wktLiteral` (plus GeoJSON, GML, and KML) triples and accelerates distance, bounding-box, and topological filters with a Hilbert R-tree, a spatial bounding-box index. Feeder connections carry numeric distances on RDF 1.2 triple annotations, which `SERVICE path:search` traverses with Dijkstra or Yen's k-shortest algorithm.

How does a single query locate the substation closest to an outage and compute the shortest weighted path supplying it from reserve power?

```mermaid
flowchart LR
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN (Hilbert R-tree)"]
    knn --> target["Faulted substation"]
    reserve["Reserve station"] --> route["SERVICE path:search (Dijkstra over grid:km)"]
    target --> route
    route --> answer["Shortest feeder path + total km"]
```

Both operators execute inside one SPARQL snapshot, so spatial filters and weighted routes always observe the exact same network commit. Explore's Map view renders located assets on an offline MapLibre GL JS basemap and draws predicate-colored great-circle arcs across connected links.

![Explore Map view rendering located links as predicate-colored great-circle arcs](../images/map-arcs.png)

## Worked example

The following synthetic power-grid dataset models four substations with WGS 84 coordinates and directed feeder cables showing power flow from the reserve station toward distribution substations, annotated with cable lengths in kilometers. Every command runs locally against `sparkles`.

### Locating the nearest substations

Load the substation network and build the local Hilbert R-tree spatial index.

```sh
cat > grid.ttl <<'EOF'
@prefix grid: <https://grid.example/> .
@prefix geo: <http://www.opengis.net/ont/geosparql#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

grid:sub-east a grid:Substation ;
    rdfs:label "East Reserve Station" ;
    grid:role "reserve" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.2712 37.8044)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-bay {| grid:km 11.8 |} ,
               grid:sub-west {| grid:km 19.4 |} .

grid:sub-bay a grid:Substation ;
    rdfs:label "Bay Switching Station" ;
    grid:role "switching" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.3890 37.7890)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-north {| grid:km 4.2 |} .

grid:sub-west a grid:Substation ;
    rdfs:label "West Substation" ;
    grid:role "distribution" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.4650 37.7680)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-north {| grid:km 5.1 |} .

grid:sub-north a grid:Substation ;
    rdfs:label "North Substation" ;
    grid:role "distribution" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.4194 37.7749)"^^geo:wktLiteral ] .
EOF

sparkles load --create --loc ./grid grid.ttl
sparkles index geo build --loc ./grid
```

Save the following query as `nearest.rq` to find the three closest substations to a reported outage coordinate using geodesic WGS 84 distance (`geof:metricDistance`).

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

Run the query against `./grid`.

```sh
sparkles query --loc ./grid --query nearest.rq
```

The query ranks the substations in meters from the outage point (double values rounded to one decimal place):

```text
?station                         ?label                  ?meters
<https://grid.example/sub-north> "North Substation"      518.3
<https://grid.example/sub-bay>   "Bay Switching Station" 2595.4
<https://grid.example/sub-west>  "West Substation"       4542.8
```

### Routing reserve power to the faulted substation

Save the following query as `reroute.rq` to combine the spatial nearest-neighbor subquery with `SERVICE path:search`, computing the shortest weighted feeder path from each `"reserve"` station to the faulted substation. When multiple reserve stations exist, the query returns one shortest path per reachable reserve.

```sparql
PREFIX grid: <https://grid.example/>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX path: <urn:x-sparkles:path#>

SELECT ?reserve ?edge ?from ?to ?totalKm WHERE {
  {
    SELECT ?faulted WHERE {
      ?faulted a grid:Substation ;
               geo:hasGeometry/geo:asWKT ?wkt .
    }
    ORDER BY geof:metricDistance(?wkt, "POINT(-122.4150 37.7780)"^^geo:wktLiteral)
    LIMIT 1
  }
  ?reserve a grid:Substation ; grid:role "reserve" .
  SERVICE path:search {
    [] path:source ?reserve ;
       path:target ?faulted ;
       path:predicate grid:feeds ;
       path:weight grid:km ;
       path:algorithm path:shortest ;
       path:edgeIndex ?edge ;
       path:edgeSubject ?from ;
       path:edgeObject ?to ;
       path:cost ?totalKm .
  }
}
ORDER BY ?reserve ?edge
```

Run the combined query against `./grid`.

```sh
sparkles query --loc ./grid --query reroute.rq
```

Both feeder paths take two hops, so an unweighted search could choose either one. Reading `grid:km` from the RDF 1.2 annotations selects the 16.0 km route through `sub-bay` over the 24.5 km route through `sub-west`:

```text
?reserve                        ?edge ?from                           ?to                              ?totalKm
<https://grid.example/sub-east> 0     <https://grid.example/sub-east> <https://grid.example/sub-bay>   16.0
<https://grid.example/sub-east> 1     <https://grid.example/sub-bay>  <https://grid.example/sub-north> 16.0
```

## Limits

- **Edge-weight bounds:** `path:weight` requires non-negative numeric values and guarantees exact sum ties within a 2^28 weight ratio.
- **Predicate filtering:** always specify `path:predicate` so path search skips non-network metadata triples in the active graph.
- **Derived spatial indexes:** Hilbert R-tree files are derived artifacts that skip backups and rebuild automatically on open if removed.

## Related guides

- [GeoSPARQL](../search/README.md#geosparql) covers geometry literals, DE-9IM relations, CRS84/UTM/proj4 coordinate systems, shift grids, and Hilbert R-tree configuration.
- [Path search](../search/README.md#path-search) documents shortest, `kShortest`, weighted Dijkstra, and length-bounded modes.
- [Graph analysis](../guides/analyze.md) covers property paths, path search, and choke-point algorithms such as `algo:betweenness` and `algo:wcc`.
- [Maps](../visualization/explore-and-query.md#maps) covers Explore's Map view, custom basemaps, and great-circle arcs.
- [GeoSPARQL benchmarks](../benchmarks/spatial/README.md) report measured spatial scan, join, and k-NN latencies.

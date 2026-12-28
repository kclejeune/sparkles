---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial networks

During a power outage or fiber cut, dispatching crews to the closest substation by straight-line distance delays restoration if that station sits on an isolated feeder. Sparkles indexes geometries beside weighted RDF 1.2 network edges in one versioned graph, running spatial proximity lookups and shortest weighted routes on the exact same commit.

## Problem and graph model

Splitting spatial coordinates in a GIS database and feeder topology in a separate graph store breaks single-snapshot consistency when a line switches state, adds cross-system round trips, and leaves plain SPARQL property paths counting hops instead of cable kilometers or latency.

```mermaid
flowchart TD
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN<br/>(Hilbert R-tree)"]
    knn --> target["Faulted substation"]
    reserve["Reserve station"] --> route["SERVICE path:search<br/>(Dijkstra over grid:km)"]
    target --> route
    route --> answer["Shortest feeder path<br/>+ total km"]
```

- **Spatial assets:** `grid:Substation` nodes carry WGS 84 `geo:wktLiteral` geometries (or GeoJSON, GML, KML) indexed in a Hilbert R-tree for k-NN, bounding-box, and topological filters.
- **Weighted RDF 1.2 edges:** directed `grid:feeds` edges store numeric `grid:km` lengths directly as RDF 1.2 annotations (introduced in [Chapter 2](../statements-and-provenance.md)), avoiding intermediate edge-wrapper nodes.
- **Single-commit routing:** `SERVICE path:search` runs Dijkstra or Yen's k-shortest paths over edge weights against the same snapshot read by the GeoSPARQL subquery.

```turtle
PREFIX geo:  <http://www.opengis.net/ont/geosparql#>
PREFIX grid: <https://grid.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

grid:sub-east a grid:Substation ;
    rdfs:label "East Reserve Station" ;
    grid:role "reserve" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.2712 37.8044)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-bay  {| grid:km 11.8 |} ,
               grid:sub-west {| grid:km 19.4 |} .

grid:sub-bay  grid:feeds grid:sub-north {| grid:km 4.2 |} .
grid:sub-west grid:feeds grid:sub-north {| grid:km 5.1 |} .
```

## Queries and map inspection

Run proximity lookups (`geof:metricDistance`) and weighted shortest-path search (`SERVICE path:search`) on the same snapshot over HTTP:

```http
POST /{ds}/sparql
```

This query finds the shortest weighted route from `grid:sub-east` to `grid:sub-north`, picking the 16.0 km path through the bay station over the 24.5 km west alternative:

```sparql
PREFIX grid: <https://grid.example/>
PREFIX path: <urn:x-sparkles:path#>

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

Running weakly connected components and betweenness centrality over the same commit flags isolated islands and single-point feeder choke points. In Explore, the offline MapLibre GL JS view (`Shift+M`) plots located stations with predicate-colored great-circle arcs.

![Explore Map view rendering located links as predicate-colored great-circle arcs](../../images/map-arcs.png)

## Tradeoffs and limits

- **Weight bounds:** `path:weight` requires non-negative numeric values and guarantees exact tie resolution within a 2^28 weight ratio.
- **Predicate scoping:** always supply `path:predicate` so shortest-path search skips labels and metadata triples.
- **Derived spatial index:** Hilbert R-tree files memory-map on open, omit backup archives, and rebuild automatically if absent or damaged.

## Demo preset and related guides

Open `/ui/datasets?demo=geo-demo` on a running server to seed `geo-demo` with four substations, weighted feeders, starter proximity and routing queries, and a direct link to Explore's map view.

- [Text, vector, entity, and spatial search](../../features/search-and-spatial.md)
- [Paths and graph algorithms](../../features/paths-and-graph-algorithms.md)
- [Query, explore, and analytics](../../features/ui-query-and-explore.md)
- [GeoSPARQL benchmarks](../../benchmarks/spatial/README.md)

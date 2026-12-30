---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial networks

During a power outage or fiber cut, dispatching crews to the closest substation by straight-line distance delays restoration if that station sits on an isolated feeder. Sparkles indexes [OGC GeoSPARQL](https://docs.ogc.org/is/22-047r1/22-047r1.html) geometries (the Open Geospatial Consortium standard extending RDF and SPARQL with spatial vocabularies, geometry literals, and distance or topological functions) beside weighted RDF 1.2 network edges in one versioned graph, running spatial proximity lookups and shortest weighted routes on the same commit.

## Problem and graph model

Splitting spatial coordinates in a geographic information system (GIS) database and feeder topology in a separate graph store breaks single-snapshot consistency when a line switches state, adds cross-system round trips, and leaves plain SPARQL property paths counting hops instead of cable kilometers or latency.

```mermaid
flowchart TD
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN<br/>(Hilbert R-tree)"]
    knn --> target["Faulted substation"]
    reserve["Reserve station"] --> route["SERVICE path:search<br/>(Dijkstra over grid:km)"]
    target --> route
    route --> answer["Shortest feeder path<br/>+ total km"]
```

- **Spatial assets:** `grid:Substation` nodes store geometry literals in Well-Known Text (WKT, the plain-text notation from [OGC Simple Feature Access](https://www.ogc.org/standards/sfa/)) via `geo:wktLiteral`, or in [GeoJSON](https://www.rfc-editor.org/rfc/rfc7946), [GML](https://www.ogc.org/standards/gml/), and [KML](https://www.ogc.org/standards/kml/). Unqualified WKT literals, like the example below, default to longitude-first OGC GeoSPARQL CRS84 (`POINT(lon lat)`), whereas [EPSG:4326](https://epsg.io/4326) is latitude-first. Both use the World Geodetic System 1984 (WGS 84) Coordinate Reference System (CRS). A Hilbert R-tree, a spatial index ordering bounding boxes along a space-filling curve for disk locality, accelerates k-nearest-neighbor (k-NN), bounding-box, and topological filters.
- **Weighted RDF 1.2 edges:** directed `grid:feeds` edges store numeric `grid:km` lengths directly as RDF 1.2 annotations (introduced in [RDF 1.2, provenance, and time](../statements-and-provenance.md)), avoiding intermediate edge-wrapper nodes.
- **Single-commit routing:** `SERVICE path:search` runs [Dijkstra's algorithm](https://doi.org/10.1007/BF01386390) (shortest weighted path over non-negative edge weights) or Yen's k-shortest paths (enumerating the *k* lowest-cost loopless routes) over edge weights against the same snapshot read by the GeoSPARQL subquery.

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

Running weakly connected components (maximal subgraphs connected when ignoring edge direction) and betweenness centrality (the sum, over all endpoint pairs, of the fraction of shortest paths passing through a node, surfacing bottlenecks) over the same commit flags isolated islands and single-point feeder choke points. In Explore, the offline [MapLibre GL JS](https://maplibre.org/maplibre-gl-js/docs/) view (`Shift+M`) plots located stations with predicate-colored great-circle arcs (shortest paths across a sphere).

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

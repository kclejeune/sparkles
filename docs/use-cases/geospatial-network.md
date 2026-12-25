---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial asset and network analytics

During a power outage or fiber cut, dispatching crews to the physically closest station
delays restoration if that station sits on an isolated feeder. Sparkles indexes geometries
beside weighted network edges in one versioned graph, running proximity lookups and
shortest weighted routes in one query.

## Problem

Splitting coordinates in GIS and topology in another store breaks single-commit
consistency when a line updates, adds cross-system round trips and leaves plain property
paths counting hops instead of cable distance or latency.

## Graph model

One query resolves the closest faulted substation through the spatial index and routes
reserve power across weighted RDF 1.2 edges on the same commit.

```mermaid
flowchart TD
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN (Hilbert R-tree)"]
    knn --> target["Faulted substation"]
    reserve["Reserve station"] --> route["SERVICE path:search (Dijkstra over grid:km)"]
    target --> route
    route --> answer["Shortest feeder path + total km"]
```

- **Spatial assets and index:** `grid:Substation` nodes carry WGS 84 `geo:wktLiteral`
  geometries (or GeoJSON, GML, KML) indexed by a Hilbert R-tree for k-NN, bounding-box and
  topological filters.
- **Weighted RDF 1.2 edges:** directed `grid:feeds` edges store numeric `grid:km` lengths
  as triple annotations, avoiding intermediate reification tables.
- **Single-snapshot routing:** `SERVICE path:search` runs Dijkstra or Yen's k-shortest
  path over those weights on the exact commit read by the spatial subquery.

```turtle
grid:sub-east a grid:Substation ;
    rdfs:label "East Reserve Station" ;
    grid:role "reserve" ;
    geo:hasGeometry [ geo:asWKT "POINT(-122.2712 37.8044)"^^geo:wktLiteral ] ;
    grid:feeds grid:sub-bay {| grid:km 11.8 |} ,
               grid:sub-west {| grid:km 19.4 |} .

grid:sub-bay  grid:feeds grid:sub-north {| grid:km 4.2 |} .
grid:sub-west grid:feeds grid:sub-north {| grid:km 5.1 |} .
```

## Queries and workbench

- **Nearest-neighbor and routing:** `geof:metricDistance` ranks substations in meters and
  feeds weighted Dijkstra so a 16.0 km route beats a 24.5 km alternative.
- **Island and choke-point checks:** betweenness centrality and weakly connected
  components inspect the same snapshot.
- **Map inspection:** Explore plots located assets on an offline MapLibre GL JS basemap
  with predicate-colored great-circle arcs.

![Explore Map view rendering located links as predicate-colored great-circle arcs](../images/map-arcs.png)

## Status and limits

- **Weight bounds:** `path:weight` requires non-negative values and guarantees exact tie
  resolution within a 2^28 weight ratio.
- **Predicate filter:** always set `path:predicate` so traversal skips metadata triples.
- **Derived indexes:** Hilbert R-tree files memory-map on open, skip backups and rebuild
  only if removed or damaged.

## Demo and guides

Start a server with UI assets, then open
[http://localhost:3030/ui/datasets?demo=geo-demo](http://localhost:3030/ui/datasets?demo=geo-demo)
to load `geo-demo`. It seeds four substations and weighted feeders with starter queries
(nearest substations, shortest route by length, feeder lengths) and a link straight to
Explore's map view.

```sh
sparkles serve
```

- [GeoSPARQL](../search/README.md#geosparql)
- [Path search](../search/README.md#path-search)
- [Graph analysis](../guides/analyze.md)
- [Maps](../visualization/explore-and-query.md#maps)
- [GeoSPARQL benchmarks](../benchmarks/spatial/README.md)

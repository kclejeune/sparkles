---
description: Combine GeoSPARQL proximity queries with weighted RDF 1.2 path search and graph algorithms over spatial asset networks.
---

# Geospatial asset and network analytics

During a power outage or fiber cut, dispatching crews to the physically closest station
delays restoration if that station sits on an isolated feeder with no path to reserve
capacity. Sparkles indexes spatial geometries alongside weighted network edges in one
versioned graph, answering proximity lookups and shortest weighted routes in a single
SPARQL query.

## The problem

Splitting coordinates into a GIS database while storing connectivity in a separate graph
engine or application cache creates operational blind spots. A spatial table finds the
closest substation in straight-line meters yet cannot trace which reserve station feeds
it, and plain property paths count unweighted hops instead of cable distance or latency.
Copying nearest IDs across systems also adds round trips and breaks single-commit
consistency when a damaged line updates in one store while the other holds stale
coordinates.

## The graph model

How does a single query locate the substation closest to an outage and compute the
shortest weighted path supplying it from reserve power?

```mermaid
flowchart TD
    fault["Outage coordinate (WKT)"] --> knn["GeoSPARQL k-NN (Hilbert R-tree)"]
    knn --> target["Faulted substation"]
    reserve["Reserve station"] --> route["SERVICE path:search (Dijkstra over grid:km)"]
    target --> route
    route --> answer["Shortest feeder path + total km"]
```

- **Spatial assets:** substations (`grid:Substation`) store operational roles (reserve,
  switching, distribution) alongside WGS 84 `geo:wktLiteral` geometries (or GeoJSON, GML,
  and KML).
- **Hilbert R-tree index:** a spatial bounding-box index accelerates nearest-neighbor,
  bounding-box, and topological filters inside SPARQL.
- **Weighted RDF 1.2 edges:** directed `grid:feeds` edges carry numeric cable lengths
  (`grid:km`) on RDF 1.2 triple annotations, avoiding intermediate reification tables.
- **Single-snapshot routing:** `SERVICE path:search` runs Dijkstra or Yen's k-shortest
  path over those annotated weights against the exact same commit observed by the spatial
  subquery.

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

## Answers and workbench view

- **Geodesic nearest-neighbor lookup:** ranks substations in meters from a reported outage
  coordinate using `geof:metricDistance` backed by the Hilbert R-tree.
- **Weighted reserve rerouting:** chains the nearest faulted substation straight into
  weighted Dijkstra search so a shorter 16.0 km two-hop feeder beats a longer 24.5 km
  two-hop alternative.
- **Choke-point and island analysis:** runs graph algorithms such as betweenness
  centrality and weakly connected components over the same network snapshot to locate
  isolated feeders.
- **Interactive map inspection:** renders located assets and connected feeder topologies
  without exporting coordinates into an external GIS tool.

Explore's Map view renders located assets on an offline MapLibre GL JS basemap and draws
predicate-colored great-circle arcs across connected links.

![Explore Map view rendering located links as predicate-colored great-circle arcs](../images/map-arcs.png)

## Limits

- **Edge-weight bounds:** `path:weight` requires non-negative numeric values and
  guarantees exact sum ties within a 2^28 weight ratio.
- **Predicate filtering:** path searches should always set `path:predicate` so traversal
  skips non-network metadata triples in the active graph.
- **Derived spatial indexes:** Hilbert R-tree files are derived artifacts that skip
  backups and rebuild automatically on open if removed.

## Local preview and guides

### Workbench demo

Start a local server (source builds require the optional UI build for `/ui/`):

```sh
sparkles serve
```

Open [http://localhost:3030/ui/datasets?demo=geo-demo](http://localhost:3030/ui/datasets?demo=geo-demo)
to launch the **Geospatial network** preset in **Load a demo dataset**. **Load demo data**
creates the `geo-demo` dataset with the four substations, WKT coordinates, and weighted
feeders, then offers three prefilled starter queries and a **See the feeders on the map**
link into Explore:

- **The three substations nearest an outage:** ranks the substations by distance in meters
  from a reported point.
- **The shortest feeder route by length:** finds the route from the reserve station with
  the fewest kilometers in total.
- **Feeders and their lengths:** reads the length that annotates each feeder.

### Related guides

- [GeoSPARQL](../search/README.md#geosparql) covers geometry literals, DE-9IM relations,
  coordinate systems, shift grids, and Hilbert R-tree configuration.
- [Path search](../search/README.md#path-search) documents shortest, `kShortest`, weighted
  Dijkstra, and length-bounded modes.
- [Graph analysis](../guides/analyze.md) covers property paths, path search, and
  choke-point algorithms such as `algo:betweenness` and `algo:wcc`.
- [Maps](../visualization/explore-and-query.md#maps) covers Explore's Map view, custom
  basemaps, and great-circle arcs.
- [GeoSPARQL benchmarks](../benchmarks/spatial/README.md) report measured spatial scan,
  join, and k-NN latencies.

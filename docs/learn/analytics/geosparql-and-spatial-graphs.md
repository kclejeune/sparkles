---
description: Geometry literals, coordinate systems and topological predicates determine whether a service site falls inside an outage region.
---

# GeoSPARQL and spatial graphs

A network operator receives an outage polygon and a list of service sites. A site on
the boundary touches the affected area. A policy limited to the interior excludes it.
GeoSPARQL makes that choice explicit in the query.

## Features and geometry literals

A feature identifies the site across surveys. A geometry describes its position or
extent. This standalone example gives a site a point geometry and represents an outage
by a rectangle. Well-known text (WKT) lists coordinates in a typed literal.

```turtle
PREFIX ops: <https://ops.example/>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>

ops:billing-api ops:hostedAt ops:east .
ops:east geo:hasGeometry [
    geo:asWKT "POINT (2 2)"^^geo:wktLiteral
] .
ops:outage geo:hasGeometry [
    geo:asWKT "POLYGON ((1 1, 3 1, 3 5, 1 5, 1 1))"^^geo:wktLiteral
] .
```

The final coordinate closes the polygon ring. With no coordinate reference system
specified, GeoSPARQL WKT uses CRS84, with longitude first and latitude second.
The GeoJSON geometry below encodes the same point. Sparkles accepts its JSON text
as a literal with datatype `geo:geoJSONLiteral`.

```json
{"type":"Point","coordinates":[2,2]}
```

An explicit EPSG:4326 WKT reference uses latitude first. A test point with equal
coordinates conceals an axis swap. In CRS84, the point (2, 4) lies inside the outage
rectangle. Swapping the coordinates puts (4, 2) east of the rectangle. Distances in
degrees also differ from distances in metres. [GeoSPARQL functions](../../API.md#geosparql)
specify metric operations.

## A spatial join

The graph joins services to their sites and supplies the two geometry values to a
topological function.

```sparql
PREFIX ops:  <https://ops.example/>
PREFIX geo:  <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
SELECT ?service WHERE {
  ?service ops:hostedAt/geo:hasGeometry/geo:asWKT ?point .
  ops:outage geo:hasGeometry/geo:asWKT ?region .
  FILTER(geof:sfWithin(?point, ?region))
}
```

Billing matches. Moving the point to the eastern edge changes the answer. The table
compares three predicates for this polygon.

| Point | Within | Touches | Intersects |
|---|---|---|---|
| (2, 2) | True | False | True |
| (3, 2) | False | True | True |
| (4, 2) | False | False | False |

## Interior, boundary and exterior

The dimensionally extended nine-intersection model (DE-9IM) partitions each geometry
into interior, boundary and exterior. The nine pairs form a matrix. Each entry records
an empty intersection or its dimension, from zero for a point through two for an area.

A point has an empty boundary. At (3, 2) its interior meets the polygon boundary in a
zero-dimensional intersection and misses the polygon interior. Touching allows that
case. Within requires an interior intersection and excludes points in the exterior.
An intersection test includes either contact.

## Spatial index candidates

An R-tree groups geometries under nested bounding rectangles. A search can discard
a subtree whose rectangle misses the query region. A point inside a polygon's hole
still lies inside its bounding rectangle, so a surviving candidate needs a geometry
test. Sparkles uses a [Hilbert R-tree](../../search/README.md#geosparql) to group
nearby entries in storage.

A computed relation also differs from a stored edge. With query rewriting disabled,
a triple pattern for the within predicate matches assertions. The filter above
computes the relation from the coordinates even when no such triple was loaded.

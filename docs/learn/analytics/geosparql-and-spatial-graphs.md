---
description: Geometry literals, coordinate systems and topological predicates determine whether a service site falls inside an outage region.
---

# GeoSPARQL and spatial graphs

A network operator receives an outage polygon and a list of service sites. A site resting
on the polygon boundary touches the affected area, whereas a policy limited to strict
interior containment excludes it, and GeoSPARQL makes that distinction explicit in the
query.

## Features and geometry literals

In GeoSPARQL, a feature identifies the physical site across surveys while a geometry
describes its spatial position or extent. The standalone example below assigns a point
geometry to a site and models the outage as a rectangle using Well-Known Text (WKT)
literals.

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

Repeating the first vertex closes the polygon ring. When no coordinate reference system
appears in the literal, GeoSPARQL WKT defaults to CRS84, ordering longitude first and
latitude second. The GeoJSON geometry below encodes the same point, which Sparkles accepts
as a `geo:geoJSONLiteral`.

```json
{"type":"Point","coordinates":[2,2]}
```

An explicit EPSG:4326 WKT reference reverses the order to latitude first. A symmetric test
point with equal coordinates conceals an axis swap, whereas in CRS84 the asymmetric point
(2, 4) lies inside the outage rectangle while swapping its coordinates moves (4, 2) east
of the rectangle. Distances in degrees also differ from distances in metres, so
[GeoSPARQL functions](../../API.md#geosparql) define metric operations explicitly.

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

Billing matches, whereas moving its site onto the eastern edge changes the predicate
outcome as shown below.

| Point | Within | Touches | Intersects |
|---|---|---|---|
| (2, 2) | True | False | True |
| (3, 2) | False | True | True |
| (4, 2) | False | False | False |

## Interior, boundary and exterior

The dimensionally extended nine-intersection model (DE-9IM) partitions each geometry into
its interior, boundary and exterior. Its nine pairwise intersections form a matrix whose
entries record either an empty intersection or a dimension from 0 for a point through 2
for an area.

Because a point has an empty boundary, the point at (3, 2) meets the polygon boundary in a
zero-dimensional intersection while missing the polygon interior. `sfTouches` accepts that
boundary contact, `sfWithin` demands an interior intersection with no exterior contact,
and `sfIntersects` accepts either case.

## Spatial index candidates

An R-tree groups geometries inside nested bounding rectangles so a query can prune any
subtree whose rectangle misses the search region. Because a point inside a polygon's hole
still falls inside its bounding rectangle, each surviving candidate undergoes an exact
geometry check. Sparkles organizes storage entries with a
[Hilbert R-tree](../../search/README.md#geosparql) to cluster nearby geometries.

A computed topological predicate also differs from an asserted edge. With query rewriting
disabled, a triple pattern for `geo:sfWithin` matches only asserted triples, whereas the
`FILTER` query above computes containment from coordinates even when no topological triple
was loaded.

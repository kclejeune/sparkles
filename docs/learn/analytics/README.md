---
description: Text, vectors, geometry and network structure supply different kinds of evidence for an incident investigation.
---

# Search, vectors, geospatial data and graph analytics

An incident report mentions a ledger timeout. A search can find relevant reports,
a spatial test can place an affected site in a region, and a dependency traversal can
identify upstream services. Each answer has a different unit of evidence.

## From a report to a service

In the [operations dataset](../rdf-graphs.md#named-graphs-and-the-operations-dataset),
the word “ledger” occurs in both a database label and an incident label. The incident
affects billing. Its text alone leaves the affected service ambiguous. A join through
the affected service IRI resolves that ambiguity.

## Chapter sections

1. [Full-text and vector search](full-text-and-vector-search.md) combines lexical and
   embedding ranks before joining a passage to a service.
2. [GeoSPARQL and spatial graphs](geosparql-and-spatial-graphs.md) places a site
   inside a region and tests the boundary case.
3. [Graph algorithms](graph-algorithms.md) projects dependency edges into a network
   for path, ranking and community analysis.

The [search guide](../../search/README.md) lists the index requirements. The
[geospatial network example](../../use-cases/geospatial-network.md) combines a spatial
lookup with a weighted route through a power grid.

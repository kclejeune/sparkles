---
description: Graph and dataset encodings preserve different parts of a service catalog as it moves between files, APIs and stores.
---

# RDF serialization and syntax

The telemetry feed reports that an incident affects the billing API. A graph export carries
that triple, whereas a dataset export also preserves the named graph that supplied it. The
choice of serialization determines which provenance queries still work after a reload.

## One edge in two scopes

The [operations dataset](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
places the incident in a named graph. N-Triples writes the edge as three terms in order,
followed by a period.

```ntriples
<https://ops.example/inc-408> <https://ops.example/affects> <https://ops.example/billing-api> .
```

N-Quads adds a fourth term after the object for a named graph. A line without that term
belongs to the default graph.

```nquads
<https://ops.example/inc-408> <https://ops.example/affects> <https://ops.example/billing-api> <https://ops.example/telemetry-feed> .
```

Because escapes keep literal line breaks on a single physical line, both formats suit
line-oriented tools. A parser still scopes blank node labels to the entire document, so
parsing each line independently splits any blank node shared across multiple lines.

## Abbreviations and base IRIs

Turtle shortens repeated namespaces and groups triples by subject. TriG adds graph
blocks to that syntax. The following TriG document expands to the single N-Quads line.

```trig
BASE <https://ops.example/>
PREFIX ops: <https://ops.example/>
GRAPH ops:telemetry-feed {
    <inc-408> ops:affects ops:billing-api .
}
```

Here `BASE` resolves the relative `<inc-408>` subject and `PREFIX` expands the remaining
three names. Because the base IRI is absolute, moving the file leaves every subject
unchanged; a document that relies on its retrieval URL for the base can mint different
subjects whenever its location changes.

## JSON and XML exchange

A JSON client might send the target as a string. The JSON-LD context below gives that
string an IRI interpretation and maps the field name to the predicate. The resulting
graph matches the N-Triples example.

```json
{
  "@context": {
    "affects": { "@id": "https://ops.example/affects", "@type": "@id" }
  },
  "@id": "https://ops.example/inc-408",
  "affects": "https://ops.example/billing-api"
}
```

Removing the type coercion turns the object into a string literal, so the characters
survive while a join against the billing subject fails. Sparkles also reads named graphs
expressed with JSON-LD graph objects and resolves
[registered remote contexts](../../querying/formats-and-tooling.md#remote-contexts-and-limits)
locally.

RDF/XML uses XML namespaces for predicate names and distinguishes resource references
from element text. The same graph looks like this in an XML pipeline.

```xml
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
         xmlns:ops="https://ops.example/">
  <rdf:Description rdf:about="https://ops.example/inc-408">
    <ops:affects rdf:resource="https://ops.example/billing-api"/>
  </rdf:Description>
</rdf:RDF>
```

Because RDF/XML carries a single graph, sender and receiver must agree separately on its
destination graph name. Its XML element syntax also requires each predicate IRI to split
into a namespace and a legal XML local name.

## Binary transfer and round trips

Jena clients and Sparkles exchange [RDF Thrift and RDF Protobuf](../../querying/formats-and-tooling.md#rdf-12-and-result-formats),
which encode quads as typed binary records instead of spelling out RDF text. Inspecting
those records requires a matching decoder, and SPARQL query result formats use separate
media types.

A round-trip test checks dataset isomorphism, comparing parsed datasets up to a consistent
renaming of blank nodes while verifying graph membership, literal spelling, datatype and
language. Comparing raw file bytes also checks incidental formatting choices such as prefix
names and statement order.

For example, copying the incident edge into the default graph produces two distinct quads,
yet projecting both onto triples and taking their union yields a single triple. No decoder
can reconstruct the two original graph memberships from that union, and a count of distinct
subjects misses the loss as well.

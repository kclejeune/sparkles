---
description: Graph and dataset encodings preserve different parts of a service catalog as it moves between files, APIs and stores.
---

# RDF serialization and syntax

The telemetry feed says that an incident affects the billing API. A graph export carries
that fact. A dataset export also carries the name of the feed that supplied it. The choice
determines which queries still work after a reload.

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

Both formats suit line readers. Escapes keep line breaks inside a literal on one physical
line. A parser still shares blank node labels across the document. Parsing each line as
a separate document splits a node that appears on several lines.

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

The base resolves the relative subject. The prefix expands the other three names. Moving
the file leaves the result unchanged because the base is absolute. A document that relies
on its retrieval URL for the base can produce different subjects after a move.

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

Removing the type coercion makes the object a string literal. The spelling survives,
but a join against the billing subject fails. Sparkles also reads named graphs expressed
with JSON-LD graph objects. The server resolves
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

RDF/XML carries one graph. The sender and receiver must agree separately on its
destination. A predicate also needs a split into an XML namespace and a legal local name.

## Binary transfer and round trips

Jena clients and Sparkles exchange [RDF Thrift and RDF Protobuf](../../querying/formats-and-tooling.md#rdf-12-and-result-formats).
Both use typed binary records. They support quads and avoid spelling every term as RDF
source text. Inspecting a record requires a decoder that understands the encoding. The
SPARQL result formats have their own media types.

A round-trip test compares parsed datasets under a consistent renaming of blank nodes.
It checks graph membership, literal spelling, datatype and language. Comparing file bytes
also tests incidental choices such as prefix names and statement order.

For example, copying the incident edge into the default graph gives two quads. Projecting
both onto triples and taking their union yields one triple. No decoder can reconstruct
the two graph memberships from that union. A count of distinct subjects would miss the
loss as well.

---
description: Stable IRIs, local blank nodes and shared vocabularies distinguish services, classifications, publications and observations.
---

# Identity and shared vocabularies

A service survives a change of owner, a new display name and a move to another host.
An identifier based on any of those attributes splits the service history at the first
change. A stable IRI keeps both incidents and current ownership attached to one subject.

## Names across datasets

The [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
uses a URI namespace under a domain the publisher controls. Its policy reserves the
checkout name across renames and retires it when the service closes. A replacement
service receives a fresh name. An HTTP redirect between pages leaves the two RDF terms
distinct.

The deployment, service and documentation page have different lifetimes. A release
record can name all three without copying their attributes.

```turtle
PREFIX ops:    <https://ops.example/>
PREFIX schema: <https://schema.org/>
PREFIX prov:   <http://www.w3.org/ns/prov#>

ops:checkout schema:name "Checkout API"@en .
ops:release-17 a prov:Activity ;
    ops:deploys ops:checkout .
<https://runbooks.example/checkout> a schema:WebPage ;
    schema:about ops:checkout .
```

Declaring the page identical to the service under OWL would let an inference about
the page apply to the service. The Schema.org relation records the subject of the
page without that consequence.

## Local structure and skolemization

A maintenance window owned by one record needs no external name. Its blank node connects
the weekday and duration so that a second window cannot mix the two pairs.

```turtle
PREFIX ops: <https://ops.example/>
ops:checkout ops:maintenanceWindow
    [ ops:weekday "Sunday" ; ops:durationMinutes 30 ],
    [ ops:weekday "Friday" ; ops:durationMinutes 10 ] .
```

A join through the window gives two pairs. Flattening both weekdays and both durations
onto the service gives four. A later feed that edits the Sunday window cannot rely on
the blank node label from an export. The label has document scope.

Skolemization replaces each blank node consistently with a fresh, globally unique IRI.
A publisher can reserve a namespace under `/.well-known/genid/` for these names. Keeping
the mapping lets subsequent exports preserve references. Minting new names on each run
prevents those joins. A window with its own scheduling and cancellation records merits a
persistent application identifier.

## Classes and editorial categories

RDFS expresses a logical inclusion between classes. SKOS describes concepts arranged for
navigation. Both hierarchies can mention billing without giving them the same semantics.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

ops:BillingService rdfs:subClassOf ops:Service .
ops:billing-api a ops:BillingService ;
    ops:topic ops:invoicing .
ops:invoicing a skos:Concept ;
    skos:prefLabel "Invoicing"@en ;
    skos:altLabel "Billing"@en ;
    skos:broader ops:payments .
```

RDFS infers that billing is a service. The broader topic supports a search facet.
Assigning the narrower topic does not make the API an instance of payments. A query
that expands the facet follows the broader links explicitly.

## Dataset descriptions

[DCAT](https://www.w3.org/TR/vocab-dcat-3/) distinguishes a dataset from its distributions.
A catalog published as TriG and N-Quads has one dataset description and two distributions.
Download URLs belong to the distributions. A [PROV-O](https://www.w3.org/TR/prov-o/)
generation activity can identify the export run responsible for each file.

This distinction also determines the scope of a correction. A broken download link
changes one distribution. A disputed dependency needs a
[statement record](rdf-12-and-provenance.md) tied to the source that reported it.

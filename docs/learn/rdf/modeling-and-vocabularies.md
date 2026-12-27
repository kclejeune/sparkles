---
description: Stable IRIs, local blank nodes and shared vocabularies distinguish services, classifications, publications and observations.
---

# Identity and shared vocabularies

A service survives a change of owner, a new display name and a move to another host.
An identifier based on any of those attributes splits the service history at the first
change. A stable IRI keeps both incidents and current ownership attached to one subject.

## Names across datasets

The [operations catalog](../rdf-graphs.md#named-graphs-and-the-operations-dataset)
uses a URI namespace under a domain the publisher controls, reserving the checkout IRI
across renames and retiring it when the service closes so a replacement receives a fresh
name. Because RDF compares IRIs syntactically without dereferencing HTTP, a web redirect
between two pages still leaves their RDF terms distinct.

A service, its release deployment and its documentation page have independent lifetimes,
so a release record can link all three without conflating them or copying their attributes.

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

Equating the runbook page with the service under `owl:sameAs` would transfer properties
and types of the web page onto the service. The Schema.org `schema:about` relation links
the page to its subject without merging their identities.

## Local structure and skolemization

A maintenance window owned by one record needs no external name. Its blank node connects
the weekday and duration so that a second window cannot mix the two pairs.

```turtle
PREFIX ops: <https://ops.example/>
ops:checkout ops:maintenanceWindow
    [ ops:weekday "Sunday" ; ops:durationMinutes 30 ],
    [ ops:weekday "Friday" ; ops:durationMinutes 10 ] .
```

Joining through each window blank node preserves the two exact pairs, whereas flattening
both weekdays and both durations directly onto the service mixes them into four pairs.
Because blank node labels have document scope, a later feed that updates the Sunday
window cannot address it through an exported label.

Skolemization replaces each blank node consistently within the graph with a fresh,
globally unique IRI, often under a reserved `/.well-known/genid/` namespace; deterministic
identifier generation is optional under RDF 1.2. Persisting that mapping lets later
exports preserve cross-references, while minting fresh identifiers on every run breaks
those joins. Once a maintenance window needs its own scheduling or cancellation records,
it warrants a persistent application IRI.

## Classes and editorial categories

RDFS expresses logical set inclusion between classes, whereas SKOS arranges concepts into
a taxonomy for navigation and search. Both hierarchies can mention billing without
assigning it the same logical semantics.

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

Under RDFS, every `ops:BillingService` is automatically inferred to be an `ops:Service`.
In SKOS, linking invoicing to payments through `skos:broader` organizes a search facet
without making the billing API an instance of payments, so a query expanding the facet
must traverse those broader links explicitly.

## Dataset descriptions

[DCAT](https://www.w3.org/TR/vocab-dcat-3/) separates a logical dataset from its
serialized distributions. A catalog published in both TriG and N-Quads has one dataset
description and two distributions, with download URLs attached to each distribution and
a [PROV-O](https://www.w3.org/TR/prov-o/) generation activity identifying the export run
that produced each file.

That separation also scopes corrections cleanly: a broken download link updates one
distribution, whereas a disputed dependency requires a
[statement record](rdf-12-and-provenance.md) tied to the source that reported it.

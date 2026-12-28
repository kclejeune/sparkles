---
description: Learn RDF triples, global IRIs, schema-free graph merging, Turtle syntax, typed literals, blank nodes, named graphs, and standard vocabularies.
---

# 1. Graphs, IRIs, and triples

A service catalog records which team owns each service. A telemetry pipeline records which services depend on sensitive databases. When both publishers use the same global identifier for a service, the Resource Description Framework (RDF) merges their records automatically without join keys or migration scripts.

## Triples and global identity

An RDF graph is a mathematical set of directed, labeled edges called **triples**. Every triple has three positions in fixed order: subject, predicate, and object.

```mermaid
flowchart LR
    subj["Subject (Node)"] -->|"Predicate (Relationship IRI)"| obj["Object (Node or Literal)"]
```

Written in full without shorthand, three facts about an operations platform take three period-ended lines:

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

Every angle-bracketed token is an **IRI** (Internationalized Resource Identifier), a Unicode generalization of a URL. Sparkles compares IRIs as opaque global names and never fetches them over the network. Because `<https://ops.example/billing-api>` appears verbatim as an object in line 2 and a subject in line 3, the two edges connect into one graph path.

Combining two RDF graphs is plain set union. If a second team publishes a file naming `<https://ops.example/billing-api>` with an owner or an incident, loading both files merges all edges onto the same node with zero schema coordination.

## Turtle syntax and prefixes

Full IRIs are verbose for humans. **Turtle** (Terse RDF Triple Language) binds short prefixes with `PREFIX` (or `@prefix`), abbreviates `rdf:type` as `a`, chains predicates on one subject with semicolons, and chains objects on one predicate with commas:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:checkout a ops:Service ;
    rdfs:label "Checkout API"@en , "API de paiement"@fr ;
    ops:dependsOn ops:billing-api , ops:session-cache .

ops:billing-api a ops:Service ;
    ops:dependsOn ops:ledger-db .

ops:ledger-db a ops:PiiStore .
```

Because `ops:billing-api` is shared across both blocks, the parser builds one connected graph.

## Literals and blank nodes

Subjects must be IRIs or blank nodes, and predicates must be IRIs. Objects may be IRIs, literals, blank nodes, or (in RDF 1.2) triple terms.

### Typed and language-tagged literals

A **literal** holds a scalar value paired with an XML Schema datatype (`xsd:`) or a BCP 47 language tag:

- **Plain and language strings:** `"Sunday"` defaults to `xsd:string`; `"Checkout API"@en` carries a BCP 47 language tag (`en`).
- **Numbers and booleans:** bare decimals like `99.95` parse as `xsd:decimal`, whole numbers as `xsd:integer`, and unquoted `true` or false tokens as booleans.
- **Dates and timestamps:** `"2026-09-15"^^xsd:date` and `"2026-09-15T12:00:00Z"^^xsd:dateTime` preserve exact lexical spelling while supporting value comparisons in queries.

Two literals with different lexical forms such as `"1"^^xsd:integer` and `"01"^^xsd:integer` compare equal numerically in SPARQL filters while remaining distinct RDF terms in storage.

### Blank nodes

A **blank node** represents an unnamed local resource that external graphs never reference by IRI. Inline square brackets `[ ... ]` create a compact anonymous structure for composite attributes such as a maintenance window:

```turtle
PREFIX ops: <https://ops.example/>

ops:checkout ops:maintenanceWindow [
    ops:weekday "Sunday" ;
    ops:durationMinutes 30
] .
```

Explicit labels like `_:win1` are scoped to the file being parsed; loading the same file twice mints fresh internal blank-node identities each time. Give an entity a stable IRI whenever another graph or query will refer back to it.

## Named graphs and the operations dataset

An RDF **dataset** contains one default graph and zero or more **named graphs**, each identified by an IRI (or blank node). Adding a graph name to a triple produces a **quad**. Named graphs separate sources of truth, isolate untrusted feeds, and carry access-control boundaries.

**TriG** extends Turtle with `GRAPH` blocks. The following operations dataset puts the curated platform catalog in the default graph and an external telemetry feed in `ops:telemetry-feed`. Save it as `ops-catalog.trig` to run the examples across Chapters 1 through 6:

```trig
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:checkout a ops:Service ;
    rdfs:label "Checkout API"@en , "API de paiement"@fr ;
    ops:owner ops:team-commerce ;
    ops:runbook <https://runbooks.example/checkout> ;
    ops:sloTarget 99.95 ;
    ops:lastReviewed "2026-09-15"^^xsd:date ;
    ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] ;
    ops:dependsOn ops:billing-api , ops:session-cache .

ops:billing-api a ops:Service ;
    rdfs:label "Billing API"@en ;
    ops:owner ops:team-payments ;
    ops:runbook <https://runbooks.example/billing> ;
    ops:sloTarget 99.99 ;
    ops:dependsOn ops:ledger-db .

ops:refund-worker a ops:Service ;
    rdfs:label "Refund worker"@en ;
    ops:owner ops:team-payments ;
    ops:dependsOn ops:payments-gateway .

ops:status-page a ops:Service ;
    rdfs:label "Status page"@en ;
    ops:owner ops:team-platform ;
    ops:runbook <https://runbooks.example/status> ;
    ops:sloTarget 99.9 ;
    ops:dependsOn ops:session-cache .

ops:ledger-db a ops:PiiStore ;
    rdfs:label "Customer ledger database"@en .

ops:session-cache a ops:CacheStore ;
    rdfs:label "Session cache"@en .

GRAPH ops:telemetry-feed {
    ops:payments-gateway owl:sameAs ops:billing-api .
    ops:inc-408 a ops:Incident ;
        rdfs:label "Ledger connection timeout"@en ;
        ops:affects ops:billing-api .
}
```

In the default graph, `ops:refund-worker` depends on `ops:payments-gateway` and has no runbook. The alias identifying that gateway as `ops:billing-api` lives strictly inside `ops:telemetry-feed`.

Load the dataset into a local Sparkles directory to verify it:

```sh
sparkles load --create --loc ./ops-book ops-catalog.trig
```

## Standard vocabularies

Reusing well-known vocabularies lets tools, reasoners, and external datasets interoperate without custom adapters.

| Prefix | Standard | Common terms |
|---|---|---|
| `rdf:` | RDF core | `rdf:type` (`a`), `rdf:reifies`, `rdf:langString` |
| `rdfs:` | RDF Schema | `rdfs:label`, `rdfs:comment`, `rdfs:subClassOf`, `rdfs:domain`, `rdfs:range` |
| `xsd:` | XML Schema Datatypes | `xsd:string`, `xsd:integer`, `xsd:decimal`, `xsd:date`, `xsd:dateTime` |
| `skos:` | Simple Knowledge Organization System | `skos:prefLabel`, `skos:altLabel`, `skos:broader`, `skos:ConceptScheme` |
| `dcterms:` | Dublin Core Terms | `dcterms:title`, `dcterms:creator`, `dcterms:created`, `dcterms:source` |

For bulk loading, tabular mappings, and serialization formats, see [Storage, loading, and mappings](../features/storage-and-loading.md).

Continue to [Chapter 2: RDF 1.2, provenance, and time](statements-and-provenance.md) to attach sources, quotes, and validity windows directly to graph edges.

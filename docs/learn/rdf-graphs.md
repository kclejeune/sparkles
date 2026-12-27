---
description: Build semantic graphs from scratch with RDF 1.2 triples, global IRIs, prefix shorthand, literals, blank nodes, triple terms, named graphs, and the vocabulary stack.
---

# RDF graphs

A service catalog names the owner of a service. A telemetry feed names the service
in an incident report. The Resource Description Framework (RDF) connects these records
when both publishers use the same identifier.

[Serialization and syntax](rdf/serialization-and-syntax.md) compares file formats for
the catalog. [Statement provenance](rdf/rdf-12-and-provenance.md) separates a claim
from its source. [Identity and vocabularies](rdf/modeling-and-vocabularies.md) explains
which names need to survive a change of publisher.

## Triples and graph edges

An RDF graph is a set of directed, labeled edges. Each edge is a **triple** with three
positions in fixed order.

```mermaid
flowchart TD
    subj["Subject (Source Node)"] -->|"Predicate (Directed Edge Label)"| obj["Object (Target Node or Literal)"]
```

Written without shorthand, three operations facts take three period-ended lines.

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

Because `<https://ops.example/billing-api>` appears verbatim as object and subject, the
two edges join into one path through the shared identifier.

### Global identifiers (IRIs)

Each angle-bracketed name is an **IRI** (Internationalized Resource Identifier), a Unicode
generalization of a URL. A domain or URN namespace gives a publisher control over the names it assigns.
Sparkles compares IRIs directly without fetching a page. Predicates also have IRIs, so
the same graph can describe a relationship with labels and logical axioms.

### Turtle and prefix shorthand

Turtle writes RDF in a form suited to editing by hand. `PREFIX` binds a short alias to a
base IRI so `ops:checkout` expands to `<https://ops.example/checkout>`. Older files write
`@prefix ops: <https://ops.example/> .` with the same meaning.

The keyword `a` abbreviates `rdf:type`. A semicolon introduces another predicate for
the same subject, a comma introduces another object for the same predicate, and a period
ends the block.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:checkout a ops:Service ;
    rdfs:label "Checkout API"@en , "API de paiement"@fr ;
    ops:dependsOn ops:billing-api .

ops:billing-api a ops:Service ;
    ops:dependsOn ops:ledger-db .

ops:ledger-db a ops:PiiStore .
```

Repeating `ops:billing-api` and `ops:ledger-db` across blocks merges them into one
connected graph; the diagram below omits language labels.

```mermaid
flowchart TD
    checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]
    checkout -->|"ops:dependsOn"| billing["ops:billing-api"]
    billing -->|"rdf:type"| service
    billing -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    ledger -->|"rdf:type"| pii["ops:PiiStore"]
```

### RDF 1.2 term kinds

Subjects must be IRIs or blank nodes, predicates must be IRIs, and objects may be any of
four disjoint term kinds.

- **IRIs:** global names (`ops:checkout`) for entities, classes, and predicates that cross
  datasets.
- **Literals:** scalar values paired with a datatype IRI, such as `"Checkout API"@en`
  for language-tagged text, `"2026-09-15"^^xsd:date` for dates, or bare numbers and
  booleans. Numeric equality compares mathematical values, while term identity preserves
  the original lexical spelling.
- **Blank nodes:** unnamed local entities written inline with `[ ... ]` or `_:name`, for
  small composite values that external datasets never reference by name. Labels like
  `_:b0` are scoped to one file, though one dataset can share a blank node across named
  graphs.
- **Triple terms:** written `<<( s p o )>>`, placing an entire triple in object position
  so a graph can describe its own statements.

```turtle
PREFIX ops: <https://ops.example/>
ops:checkout ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] .
```

## Statements about statements

A dependency review records a source and a verification date for one edge. RDF 1.2
places both properties in an annotation after the object.

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

That annotation expands to the dependency and three triples about a reifier. The
reifier links the source and date to the same triple term.

```mermaid
flowchart TD
    edge["Asserted: billing-api dependsOn ledger-db"]
    reifier["Reifier _:r"] -->|"rdf:reifies"| term["<<( billing-api dependsOn ledger-db )>>"]
    reifier -->|"prov:wasDerivedFrom"| doc["ops:arch-doc-42"]
    reifier -->|"ops:verifiedOn"| dt["2026-09-15 (xsd:date)"]
    edge -.->|"annotated by"| reifier
```

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db .
_:r rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:arch-doc-42 ;
    ops:verifiedOn "2026-09-15"^^xsd:date .
```

Independent reviews can use distinct reifiers for the same triple. A reifier alone
leaves the claim unasserted, so a review can also describe a retired dependency.

## Named graphs and the operations dataset

A dataset holds one default graph and zero or more named graphs. A graph name is an
IRI or a blank node. Pairing a triple with its graph gives a quad. The operations
dataset keeps the catalog in the default graph and the telemetry feed in a named graph.

```mermaid
flowchart LR
    subgraph defaultGraph["Default graph (platform catalog)"]
        rw["ops:refund-worker"] -->|"ops:dependsOn"| pg["ops:payments-gateway"]
        co["ops:checkout"] -->|"ops:dependsOn"| ba["ops:billing-api"]
        ba -->|"ops:dependsOn"| ld["ops:ledger-db"]
    end
    subgraph telemetryGraph["Named graph: ops:telemetry-feed"]
        pg2["ops:payments-gateway"] -->|"owl:sameAs"| ba2["ops:billing-api"]
        inc["ops:inc-408"] -->|"ops:affects"| ba2
    end
```

In the default graph, the refund worker stops at the payments gateway and has no
runbook. The `owl:sameAs` link to `ops:billing-api` lives only inside
`ops:telemetry-feed`. Both facts drive the queries and policy checks that follow.

TriG extends Turtle with `GRAPH` blocks. The following dataset contains 39 quads.

```trig
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX prov: <http://www.w3.org/ns/prov#>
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
    ops:dependsOn ops:ledger-db {| prov:wasDerivedFrom ops:arch-doc-42 ;
                                   ops:verifiedOn "2026-09-15"^^xsd:date |} .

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

The browser workbench runs on the Sparkles server.

```sh
sparkles serve
```

Open
[http://localhost:3030/ui/datasets?demo=ops-demo](http://localhost:3030/ui/datasets?demo=ops-demo)
for the built-in service operations and agent-memory preset with starter queries. It
shares the `https://ops.example/` namespace (reusing names such as `ops:checkout` and
`ops:Service`) while holding a different 71-quad dataset. To run the exact lesson
examples below in `/ui/query`, save the TriG block above as `ops-memory.trig`, create a
separate dataset on `/ui/datasets`, and load it through **Upload data**.

## Graph models

### Standard vocabularies

A shared vocabulary gives publishers common names for relationships. The choice
determines which facts a reasoner can infer.

| Layer | Key terms | Purpose |
|---|---|---|
| **RDF** | `rdf:type`, `rdf:reifies` | Graph model, class membership, and statement annotations. |
| **RDFS** | `rdfs:label`, `rdfs:subClassOf`, `rdfs:domain`, `rdfs:range` | Human labels, lightweight inheritance, and property typing. |
| **SKOS** | `skos:prefLabel`, `skos:altLabel`, `skos:broader` | Editorial taxonomies, synonyms, and search facets. |
| **OWL** | `owl:sameAs`, `owl:TransitiveProperty`, `owl:disjointWith` | Logical axioms for inference and contradiction checks. |
| **PROV-O** | `prov:wasDerivedFrom`, `prov:invalidatedAtTime` | Source tracking and claim supersession chains. |

An **upper ontology** defines domain-independent top-level categories when separate
organizations align models. **BFO** (Basic Formal Ontology), common in biomedicine and
engineering, separates enduring entities such as servers (*continuants*) from time-bounded
processes such as deployments (*occurrents*).

### Comparison with tables and property graphs

A relational catalog enforces a foreign key from each service to its owning team, while a
property graph stores a review date directly on a dependency edge. RDF instead uses shared
IRIs to merge records across independent feeds and reifiers to identify each review as its
own node. The tradeoff is an extra join from a review record to its triple term whenever a
query connects statement metadata to the underlying claim.

## Further reading

- [RDF 1.2 and result formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats)
  lists the serialization formats Sparkles reads and writes.
- [Loading data](../storage/README.md#loading-data) covers bulk loading and declarative
  mappings from CSV, JSON, Parquet, and SQLite.
- [Versioning and history](../storage/versioning.md) covers commits, snapshots, diffs, and
  [branches](../storage/versioning.md#branches-and-merges).
- [Terms and indexes](../CONCEPTS.md#terms-and-indexes) explains how Sparkles encodes RDF
  terms into compact sorted 64-bit IDs on disk.
- [Explore](../visualization/explore-and-query.md#explore) visualizes a resource and its
  neighborhood in the browser.
- [SPARQL](sparql.md) queries the catalog and updates its dependencies.

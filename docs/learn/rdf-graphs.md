---
description: Build semantic graphs from scratch with RDF 1.2 triples, global IRIs, prefix shorthand, literals, blank nodes, triple terms, named graphs, and the vocabulary stack.
---

# RDF graphs

Operational data rarely lives in one system. A service catalog tracks owners, an
architecture record tracks database access, and telemetry streams aliases and incidents.
Merging those feeds in SQL or JSON means reconciling local numeric IDs and migrating
schemas whenever new attributes arrive.

**RDF** (Resource Description Framework) breaks knowledge into uniform three-part
statements that connect automatically whenever they name the same global entity.

## Triples and graph edges

An RDF graph is a set of directed, labeled edges. Each edge is a **triple** with three
positions in fixed order:

```mermaid
flowchart TD
    subj["Subject (Source Node)"] -->|"Predicate (Directed Edge Label)"| obj["Object (Target Node or Literal)"]
```

Written without shorthand, three operations facts take three period-ended lines:

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

Because `<https://ops.example/billing-api>` appears verbatim as object and subject, the
two edges join into one path with no foreign keys or join table.

### Global identifiers (IRIs)

Each angle-bracketed name is an **IRI** (Internationalized Resource Identifier), a Unicode
generalization of a URL. Anchoring names to a domain or URN gives independent teams
collision-free identity without a central registry.

- **No HTTP fetch required:** Sparkles treats `<https://ops.example/billing-api>` as an
  opaque identifier, not a web page to download.
- **First-class predicates:** edge labels like `<https://ops.example/dependsOn>` are IRIs
  too, so labels, documentation, and logical axioms attach directly to relationships.

### Turtle and prefix shorthand

**Turtle** is the standard human-readable RDF syntax. `PREFIX` binds a short alias to a
base IRI so `ops:checkout` expands to `<https://ops.example/checkout>`. Older files write
`@prefix ops: <https://ops.example/> .` with the same meaning.

Four punctuation shortcuts remove repetition without changing the triples:

- **`a`:** shorthand for `rdf:type`.
- **Semicolon (`;`):** separates predicates sharing one subject.
- **Comma (`,`):** separates objects sharing one subject and predicate.
- **Period (`.`):** ends a subject block.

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

Repeating `ops:billing-api` and `ops:ledger-db` links those blocks into one graph (labels
omitted):

```mermaid
flowchart TD
    checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]
    checkout -->|"ops:dependsOn"| billing["ops:billing-api"]
    billing -->|"rdf:type"| service
    billing -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    ledger -->|"rdf:type"| pii["ops:PiiStore"]
```

## RDF 1.2 term kinds

Subjects must be IRIs or blank nodes, predicates must be IRIs, and objects may be any of
four disjoint term kinds:

- **IRIs:** global names (`ops:checkout`) for entities, classes, and predicates that cross
  datasets.
- **Literals:** scalar values paired with a datatype IRI, such as `"Checkout API"@en`
  for language-tagged text, `"2026-09-15"^^xsd:date` for dates, or bare numbers and
  booleans. Typed literals compare by value where the datatype defines equality, so `99.9`
  equals `99.90`.
- **Blank nodes:** unnamed local entities written inline with `[ ... ]` or `_:name`, for
  small composite values that external datasets never reference by name. Labels like
  `_:b0` are scoped to one file, though one dataset can share a blank node across named
  graphs.
- **Triple terms:** written `<<( s p o )>>`, placing an entire triple in object position
  so a graph can describe its own statements.

```turtle
ops:checkout ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] .
```

## Statements about statements

Operational facts go stale without a source and verification date. Moving every edge
attribute into a separate join table obscures the link and spreads provenance across
tables. RDF 1.2 attaches per-statement metadata directly after the object using `{| ... |}`:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

That annotation expands to four ordinary triples anchored on a **reifier** node `_:r` and
`rdf:reifies` (older docs refer to this model as RDF-star):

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

Two rules make reifiers safe for provenance and agent memory:

- **Multiple reifiers per triple:** independent auditors attach separate metadata blocks
  to the same edge without overwriting each other.
- **Reification does not assert truth:** writing only the `rdf:reifies` triples records
  metadata about a disputed or retired claim without asserting the claim itself.

## Named graphs and the operations dataset

Reifiers annotate individual edges. When an entire feed, ticket, or review batch arrives
together, RDF isolates it in a **named graph**, turning each triple into a four-tuple
`(graph, subject, predicate, object)` called a **quad**. Every dataset has one unnamed
**default graph** plus zero or more named graphs identified by an IRI or blank node.

Keeping the curated catalog separate from live telemetry splits an alias link across a
graph boundary:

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

**TriG** extends Turtle with `GRAPH` blocks so one document carries default and named
graphs (39 quads total):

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

To explore a live dataset in the browser, start the server:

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

## Standard vocabularies

Shared W3C vocabularies let tools, search indexes, and reasoners interpret common terms
without custom glue. Every layer sits in the same triple model, so a workload adopts only
what it needs.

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

## Comparison with tables and property graphs

- **Global identity:** relational rows and property-graph nodes rely on database-local
  keys, while RDF IRIs merge across independent stores without key rewriting.
- **Schema evolution:** new relationship kinds require SQL migrations or new graph labels,
  while RDF adds triples directly.
- **Edge metadata:** SQL uses join tables and property graphs attach flat key-value pairs,
  while RDF 1.2 attaches arbitrary provenance graphs via reifiers.
- **Co-located definitions:** RDF stores schemas and axioms as triples beside the data, so
  the same query inspects them and the same commit versions them.

Relational tables stay well suited to uniform records under one stable schema, and
property graphs fit single-application models. RDF fits knowledge that crosses system
boundaries, tracks provenance, or relies on checked definitions.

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

Next, [query and update the graph with SPARQL](sparql.md).

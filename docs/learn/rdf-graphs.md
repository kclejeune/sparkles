---
description: Build semantic graphs from scratch with RDF 1.2 triples, global IRIs, prefix shorthand, literals, blank nodes, triple terms, named graphs, common predicates, and the vocabulary stack.
---

# RDF graphs

Operational data rarely lives in one system. A service catalog lists owners, an architecture
record tracks database access, and live telemetry streams aliases and incidents. Merging
those feeds in SQL or JSON means reconciling local numeric IDs and migrating schemas
whenever new facts arrive.

**RDF** (Resource Description Framework) breaks knowledge into uniform three-part statements
that connect automatically whenever they name the same global entity.

## From plain facts to triples

An RDF graph is a set of directed, labeled edges. Each edge is a **triple** with three
positions in fixed order:

```mermaid
flowchart TD
    subj["Subject (Source Node)"] -->|"Predicate (Directed Edge Label)"| obj["Object (Target Node or Literal)"]
```

Written without shorthand, three facts about the operations catalog take three period-ended
lines:

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

Because the second triple's object and the third triple's subject use the exact same
identifier `<https://ops.example/billing-api>`, the two edges join into one connected path
without foreign keys or a join table.

### Global identifiers (IRIs)

Every angle-bracketed name above is an **IRI** (Internationalized Resource Identifier), a
Unicode generalization of a URL. Anchoring names to a domain or URN gives independent teams
and tools collision-free global identity with no central registry.

- **No HTTP fetch required:** Sparkles treats `<https://ops.example/billing-api>` as an
  opaque global identifier, not a web page to download.
- **Predicates are IRIs too:** edge labels like `<https://ops.example/dependsOn>` are
  first-class nodes, so the graph can attach labels, documentation, and logical rules
  directly to a relationship.

### Turtle and prefix shorthand

**Turtle** is the standard human-readable RDF format. A `PREFIX` declaration binds a short
prefix to a base IRI, and the parser concatenates the prefix with the local name (so
`ops:checkout` expands to `<https://ops.example/checkout>`):

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
```

Older Turtle files write `@prefix ops: <https://ops.example/> .` with the same meaning.
Four punctuation shortcuts keep blocks compact without changing the underlying triples:

- **`a`:** built-in shorthand for `rdf:type`, declaring class membership.
- **Semicolon `;`:** separates predicate-object pairs sharing one subject.
- **Comma `,`:** separates multiple objects sharing one subject and predicate.
- **Period `.`:** ends the current subject block.

With prefixes and shortcuts, seven triples fit into a short block:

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

Repeating `ops:billing-api` and `ops:ledger-db` links those statements into one connected
graph (labels omitted):

```mermaid
flowchart TD
    checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]
    checkout -->|"ops:dependsOn"| billing["ops:billing-api"]
    billing -->|"rdf:type"| service
    billing -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    ledger -->|"rdf:type"| pii["ops:PiiStore"]
```

## The four term kinds in RDF 1.2

Every triple `(subject, predicate, object)` draws from four disjoint term kinds. Subjects
must be IRIs or blank nodes, predicates must be IRIs, and objects may be any of the four.

### IRIs

An **IRI** (`ops:checkout`, `<https://runbooks.example/checkout>`) names a resource globally
across files and stores. Use an IRI for any entity, class, or predicate that another dataset
or query may reference.

### Literals

A **literal** holds a scalar value such as text, a number, a boolean, or a date, paired with
a datatype IRI (commonly from XML Schema `xsd:`):

- **Language-tagged strings:** append a BCP 47 tag after `@`, as in `"Checkout API"@en`
  (`rdf:langString`, or `rdf:dirLangString` in RDF 1.2 when a text direction is set).
- **Explicit typed literals:** attach a datatype IRI after `^^`, as in
  `"2026-09-15"^^xsd:date`.
- **Scalar shorthand:** bare tokens expand to typed literals (`30` for integer, `99.95` for
  decimal, `true` for boolean, `"Sunday"` for string).

Typed literals compare by value where datatypes define equality, so `99.9` and `99.90` match
as equal decimals.

### Blank nodes

A **blank node** represents an unnamed entity without a global IRI, acting like an
existentially quantified variable. Turtle writes blank nodes inline with square brackets or
with a local `_:name` label:

```turtle
ops:checkout ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] .
```

A serialized label such as `_:b0` is scoped to one document, so identical labels in separate
files denote distinct nodes. Within one dataset, the same blank node can appear in multiple
named graphs. Use blank nodes for small composite structures that external datasets do not
link to by name.

### Triple terms

A **triple term**, written `<<( s p o )>>`, places an entire triple in object position so a
graph can describe its own statements with provenance, verification dates, or confidence.

## Statements about statements

Operational facts go stale without a source and verification date. RDF 1.2 attaches
per-statement metadata with `{| ... |}` right after the object:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

That annotation expands to four ordinary triples anchored on a **reifier** node `_:r` and
`rdf:reifies`:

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

Two properties govern how reifiers behave in a store (older documentation refers to this
model as RDF-star):

- **Multiple reifiers per triple:** independent auditors or tools attach separate provenance
  blocks to the same edge without overwriting each other.
- **Reification does not assert truth:** writing only the `rdf:reifies` triples records
  metadata about a disputed or retired claim without asserting the claim itself.

## Named graphs and loading the operations memory

Reifiers annotate individual edges. When an entire feed or review pipeline arrives as one
batch, RDF isolates it in a **named graph**, turning each triple into a four-tuple
`(graph, subject, predicate, object)` called a **quad**. Every dataset has one unnamed
**default graph** plus zero or more named graphs identified by an IRI or blank node.

Keeping the curated catalog separate from live telemetry splits the alias link across a
graph boundary:

```mermaid
flowchart TD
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

In the default graph, `ops:refund-worker` stops at `ops:payments-gateway`, while the alias
linking it to `ops:billing-api` lives only inside `ops:telemetry-feed`. Separately, the
catalog omits a runbook for that service.

**TriG** extends Turtle with `GRAPH` blocks so one file can populate both default and named
graphs. Create `ops-memory.trig` and load it into a fresh local Sparkles store:

```sh
cat > ops-memory.trig <<'TRIG'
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
TRIG
sparkles load --create --loc ./ops-memory ops-memory.trig
```

Sparkles loads 39 quads into `./ops-memory`. Both the cross-graph alias and the missing
runbook drive the queries and reasoning checks on the next two pages.

## Common predicates cheat sheet

Shared W3C predicates let tools, search indexes, and reasoners interpret common
relationships without custom glue.

### Classification and schema predicates

- **`rdf:type`:** declares class membership (Turtle shorthand `a`), as in
  `ops:checkout a ops:Service`.
- **`rdfs:label`:** attaches a human-readable name to any resource or predicate, often with
  a language tag such as `"Checkout API"@en`.
- **`rdfs:subClassOf`:** states that every member of one class belongs to a broader class,
  such as `ops:PiiStore` inside `ops:SensitiveStore`.
- **`rdfs:domain` and `rdfs:range`:** declare the expected subject and object classes of a
  predicate for lightweight type inference.

### Taxonomy and search predicates

- **`skos:prefLabel` and `skos:altLabel`:** assign one preferred display term per language
  alongside synonyms or legacy aliases for search and interfaces.
- **`skos:broader`:** links a taxonomy concept to a more general concept without asserting a
  strict logical subset.

### Identity and provenance predicates

- **`owl:sameAs`:** declares that two IRIs refer to the same entity, so facts about
  `ops:billing-api` also apply to `ops:payments-gateway`.
- **`prov:wasDerivedFrom`:** links a resource or reified statement back to the document,
  feed, or artifact that produced it.

## The Semantic Web vocabulary stack

RDF, RDFS, SKOS, OWL, and upper ontologies are concentric layers stored in the same triple
model. Adopt only the layers a workload needs.

### RDF

RDF provides the graph representation itself: triples, IRIs, literals, blank nodes, triple
terms, and named graphs. Every layer above is encoded as RDF triples.

### RDFS

RDFS adds class and property hierarchies (`rdfs:subClassOf`, `rdfs:subPropertyOf`), domains,
ranges, and labels. It fits workloads needing basic inheritance and self-describing terms.

### SKOS

SKOS models editorial taxonomies, subject headings, and synonym lists (`skos:Concept`,
`skos:prefLabel`, `skos:altLabel`, `skos:broader`) for search facets and tagging.

### OWL

OWL adds description-logic axioms such as transitive properties, `owl:sameAs`, property
restrictions, and disjoint classes so a reasoner can derive edges and detect contradictions.

### Upper ontologies and BFO

An upper ontology defines domain-independent top-level categories shared across domain
ontologies. **BFO** (Basic Formal Ontology), common in biomedicine and engineering, divides
enduring entities such as servers (*continuants*) from time-bounded processes such as
deployments (*occurrents*). Upper ontologies pay off when multiple organizations align
separate domain models.

## Comparison with tables and property graphs

- **Global identity:** relational rows and property-graph nodes rely on database-local keys,
  while RDF IRIs merge across independent stores without key rewriting.
- **Schema evolution:** new relationship kinds require migrations in SQL or new schema labels
  in property graphs, while RDF adds triples directly.
- **Edge metadata:** SQL pushes edge attributes into join tables and property graphs attach
  key-value pairs to edges, while RDF 1.2 attaches arbitrary provenance graphs via reifiers.
- **Co-located definitions:** RDF stores schemas, vocabularies, and axioms as triples beside
  the data so the same query inspects them and the same commit versions them.

Relational tables remain suited to uniform records under one stable schema, and property
graphs fit single-application data. RDF fits knowledge that crosses system boundaries,
accumulates provenance, or relies on checked definitions.

## Further reading

- [RDF 1.2 and result formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats)
  lists the serialization formats Sparkles reads and writes.
- [Loading data](../storage/README.md#loading-data) covers bulk loading and declarative
  mappings from CSV, JSON, Parquet, and SQLite.
- [Versioning and history](../storage/versioning.md) explains commits, snapshots, diffs, and
  [branches](../storage/versioning.md#branches-and-merges) across a dataset.
- [Terms and indexes](../CONCEPTS.md#terms-and-indexes) explains how Sparkles encodes IRIs,
  literals, and triple terms into compact sorted 64-bit IDs on disk.
- [Explore](../visualization/explore-and-query.md#explore) visualizes a resource and its
  connected neighborhood in the browser.

Next, [query and update the graph with SPARQL](sparql.md).

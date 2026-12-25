---
description: Build semantic graphs from scratch with RDF 1.2 triples, global IRIs, prefix shorthand, literals, blank nodes, triple terms, named graphs, common predicates, and the vocabulary stack.
---

# RDF graphs

An operations assistant rarely reads from a single database. One repository lists services
and owners, an architecture document records which service queries a customer database, and
a live telemetry feed tracks aliases and active incidents. In SQL or JSON, merging those
sources means reconciling unrelated numeric IDs, writing custom join glue, and migrating
schemas whenever a new kind of fact arrives.

**RDF** (Resource Description Framework) solves that integration problem by breaking all
knowledge down into small, uniform three-part statements that connect automatically whenever
they mention the same globally named entity.

## From plain facts to triples

Mathematically, an RDF graph is a set of directed, labeled edges. Each edge is a **triple**
with three positions written in order: a **subject** (the source node), a **predicate** (the
directed edge label), and an **object** (the target node or literal value).

Before introducing any shorthand, here are three facts about the operations assistant's
services written out in full:

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

Each line ends with a period `.` and asserts one edge:

- `<https://ops.example/checkout>` has type `<https://ops.example/Service>`.
- `<https://ops.example/checkout>` depends on `<https://ops.example/billing-api>`.
- `<https://ops.example/billing-api>` depends on `<https://ops.example/ledger-db>`.

Because the second triple's object and the third triple's subject are the exact same string
`<https://ops.example/billing-api>`, the two edges join into one connected path without a
foreign-key constraint or join table.

### Why identifiers look like web addresses (IRIs)

Every angle-bracketed name above is an **IRI** (Internationalized Resource Identifier), a
Unicode generalization of a URL. IRIs solve a specific distributed-systems problem: global,
collision-free identity.

In a relational database, `service_id = 7` has meaning only inside one table. In RDF,
anchoring an identifier to a domain name (`https://ops.example/billing-api`) or a URN lets
independent teams, tools, and organizations mint names without a central coordinator and
without collisions. Two datasets that both emit `<https://ops.example/billing-api>` are
automatically talking about the same node when loaded together.

Two properties of IRIs surprise newcomers at first:

- **An IRI does not need to resolve to a live web page.** Sparkles treats
  `<https://ops.example/billing-api>` as an opaque global identifier, not a URL to fetch
  over HTTP.
- **Edge labels are IRIs too.** Predicates like `<https://ops.example/dependsOn>` are first-class
  nodes in the same namespace, which means the graph can attach human labels, documentation,
  and logical rules directly to a relationship itself.

### Reading Turtle and prefix shorthand

Writing full angle-bracketed IRIs on every line is verbose, so **Turtle** (the standard
human-readable RDF syntax) provides prefix aliases and punctuation shortcuts.

A `PREFIX` declaration binds a short prefix name to a base IRI:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
```

Whenever Turtle sees a prefixed name such as `ops:checkout`, the parser mechanically
concatenates the prefix IRI with the local name to produce `<https://ops.example/checkout>`.
Older Turtle documents write the exact same binding with a leading `@` and a trailing period,
as `@prefix ops: <https://ops.example/> .`. Both forms are valid Turtle and mean the same
thing.

Turtle adds four punctuation shortcuts that keep graphs compact without changing the
underlying triples:

- **`a`** is built-in shorthand for `rdf:type` (`<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>`),
  which declares that a subject belongs to a class.
- **Semicolon `;`** separates two predicate-object pairs that share the same subject.
- **Comma `,`** separates multiple objects that share the same subject and predicate.
- **Period `.`** terminates the current subject block.

Using prefixes and those shortcuts, a small slice of the operations graph becomes easy to
read:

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

That short snippet encodes seven triples. Repeating `ops:billing-api` and `ops:ledger-db` is
all it takes to join the statements into one graph:

```mermaid
flowchart LR
    checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]
    checkout -->|"ops:dependsOn"| billing["ops:billing-api"]
    billing -->|"rdf:type"| service
    billing -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    ledger -->|"rdf:type"| pii["ops:PiiStore"]
```

## The four kinds of term in RDF 1.2

Every triple `(subject, predicate, object)` in RDF 1.2 is built from four disjoint kinds of
term. The grammar restricts which kinds may appear in each position: subjects must be IRIs
or blank nodes, predicates must always be IRIs, and objects may be any of the four.

### IRIs

An **IRI** (`ops:checkout`, `<https://runbooks.example/checkout>`) names a resource globally
across files, databases, and organizations. Use an IRI for any entity, class, or predicate
that another file, query, or agent may reference.

### Literals

A **literal** represents a concrete scalar value such as text, a number, a boolean, or a
date. Every RDF literal carries a datatype IRI (usually from XML Schema, prefix
`xsd: <http://www.w3.org/2001/XMLSchema#>`):

- Language-tagged strings carry a BCP 47 language tag after `@` and have datatype
  `rdf:langString`, as in `"Checkout API"@en` and `"API de paiement"@fr` (or
  `rdf:dirLangString` in RDF 1.2 when the tag also specifies base text direction).
- Explicit typed literals attach a datatype IRI after `^^`, as in `"2026-09-15"^^xsd:date`.
- Common scalar forms have built-in Turtle shorthand: `30` is `"30"^^xsd:integer`, `99.95`
  is `"99.95"^^xsd:decimal`, `true` is `"true"^^xsd:boolean`, and `"Sunday"` is
  `"Sunday"^^xsd:string`.

Literals compare by typed value where semantics require it: `99.9` and `99.90` are spelled
differently yet compare as equal decimal numbers.

### Blank nodes

A **blank node** represents an unnamed entity without a global IRI. Logically, a blank node
acts like an existentially quantified variable ("there exists some maintenance window with
weekday Sunday and duration 30 minutes").

Turtle lets blank nodes be written inline with square brackets or with a local label prefixed
by `_:`:

```turtle
ops:checkout ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] .
```

Distinguish the node from its serialized label: a blank-node label such as `_:b0` has
meaning only within a single document, so `_:b0` in two separate files denotes two distinct
blank nodes. Inside one RDF dataset, however, the same blank node can be shared across
multiple named graphs. Blank nodes suit small composite structures that external datasets do
not need to reference by name; use an IRI whenever another source might link to the node
later.

### Triple terms

A **triple term**, written `<<( s p o )>>`, places an entire triple into object position so
a graph can describe its own statements. Triple terms are how RDF 1.2 attaches provenance,
verification dates, or confidence scores directly to an individual edge.

## Statements about statements

Operational memory degrades quickly if facts carry no source or freshness date. An agent
reading `ops:billing-api ops:dependsOn ops:ledger-db` needs to know which architecture
document established that dependency and when an engineer last checked it.

RDF 1.2 expresses per-statement metadata with the `{| ... |}` annotation syntax right after
the object of a triple:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

That annotation block is Turtle shorthand for four ordinary triples built around a
**reifier** node `_:r` and the standard predicate `rdf:reifies`:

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

Two properties of reifiers matter in practice:

- **One triple can carry multiple reifiers.** Two different auditors or tools can attach
  independent provenance records to the same edge without overwriting each other.
- **Reifying a triple does not assert it.** Writing only the `_:r rdf:reifies <<( ... )>>`
  block records metadata about a claim without placing the claim itself into the graph as
  true. That lets an agent store disputed or retired statements safely. (Older materials
  refer to this feature by its earlier community-group name, RDF-star.)

## Named graphs and loading the operations memory

Reifiers attach evidence to a single fact. When an entire batch of facts arrives from one
feed, tenant, or review pipeline, RDF groups them into a **named graph**.

A named graph pairs a set of triples with a graph name, which may be an **IRI** or a **blank
node** (an IRI lets queries and other datasets address the graph directly). Combining a
graph name with a triple yields a four-tuple `(graph, subject, predicate, object)` called a
**quad**. Every RDF dataset has one unnamed **default graph** plus zero or more named graphs.

**TriG** extends Turtle with `GRAPH <name> { ... }` blocks so a single file can populate
both the default graph and named graphs. The command below creates `ops-memory.trig` with
the curated platform catalog in the default graph and a live service-mesh feed in the named
graph `ops:telemetry-feed`, then loads it into a fresh local Sparkles store named
`./ops-memory`:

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

Sparkles loads 39 quads into `./ops-memory`. Notice two subtle gaps in this dataset:
`ops:refund-worker` has no `ops:runbook`, and its dependency `ops:payments-gateway` is
linked to `ops:billing-api` only inside `ops:telemetry-feed` via `owl:sameAs`. Both gaps
play a central role on the next two pages.

## Common predicates cheat sheet

Real RDF datasets reuse a small set of standard predicates from W3C namespaces so tools,
search engines, and reasoners understand common relationships immediately.

### Classification and schema predicates

- **`rdf:type`** (`http://www.w3.org/1999/02/22-rdf-syntax-ns#type`, Turtle shorthand `a`)
  states that a resource is an instance of a class, such as `ops:checkout a ops:Service`.
- **`rdfs:label`** (`http://www.w3.org/2000/01/rdf-schema#label`) attaches a human-readable
  name to any node or predicate, often with a language tag like `"Checkout API"@en`.
- **`rdfs:subClassOf`** states that every member of one class is also a member of a broader
  class, such as `ops:PiiStore rdfs:subClassOf ops:SensitiveStore`.
- **`rdfs:domain` and `rdfs:range`** declare the expected subject class and object class of
  a predicate, enabling lightweight type inference when that predicate appears in data.

### Taxonomy and search predicates

- **`skos:prefLabel` and `skos:altLabel`** (`http://www.w3.org/2004/02/skos/core#`) assign a
  single preferred display term per language alongside synonyms or legacy aliases for search
  and user interfaces.
- **`skos:broader`** links a concept in a controlled taxonomy to a more general concept
  without asserting a strict mathematical subset relationship.

### Identity and provenance predicates

- **`owl:sameAs`** (`http://www.w3.org/2002/07/owl#sameAs`) declares that two IRIs refer to
  the exact same entity, so every fact known about `ops:billing-api` also applies to
  `ops:payments-gateway`.
- **`prov:wasDerivedFrom`** (`http://www.w3.org/ns/prov#wasDerivedFrom`) links a resource or
  reified statement back to the source document, feed, or artifact that produced it.

## The Semantic Web vocabulary stack

Newcomers often encounter acronyms like RDF, RDFS, SKOS, OWL, and BFO in the same paragraph.
They are not competing formats; they are concentric layers of expressiveness stored in the
same triple model. Adopt only the layers a workload actually needs.

### RDF

RDF provides the graph representation itself: triples, IRIs, literals, blank nodes, triple
terms, and named graphs. Every layer above it is encoded as RDF triples.

### RDFS

RDF Schema adds class and property hierarchies (`rdfs:subClassOf`, `rdfs:subPropertyOf`),
domains, ranges, and labels. RDFS fits applications that need basic inheritance and
self-describing terms without complex logical constraints.

### SKOS

The Simple Knowledge Organization System models human-facing taxonomies, subject headings,
and synonym lists (`skos:Concept`, `skos:prefLabel`, `skos:altLabel`, `skos:broader`). SKOS
fits search facets, tagging schemes, and terminology where "broader than" is editorial
rather than strictly logical.

### OWL

The Web Ontology Language adds description-logic axioms such as transitive properties,
identity links (`owl:sameAs`), property restrictions, and disjoint classes. OWL fits
workloads where a reasoner must compute implied edges automatically or prove that two
statements contradict each other.

### Upper ontologies and BFO

An upper ontology defines domain-independent top-level categories that many specialized
ontologies can share. For example, **BFO** (Basic Formal Ontology), widely used in
biomedicine and engineering, separates entities that endure across time such as a physical
server or an engineer (*continuants*) from time-bounded processes such as a deployment or an
outage (*occurrents*). Adopting an upper ontology pays off when multiple organizations align
independent domain ontologies under one backbone; a small single-team operations graph
rarely needs one on day one.

## How RDF compares with tables and property graphs

Each data model makes a deliberate engineering tradeoff:

- **Global identity replaces table-local keys.** Relational tables identify rows by keys
  local to one table, and property graphs identify nodes by IDs local to one database. RDF
  identifies resources with global IRIs so datasets from separate systems merge without key
  rewriting.
- **New relationships arrive without schema migrations.** Adding a new kind of relationship
  requires a schema migration in a relational database, a new edge label or property in a
  property graph, and simply writing another triple in RDF.
- **Reifiers attach arbitrary graphs to an edge.** Relational schemas push edge attributes
  into join-table columns, property graphs attach key-value pairs directly to an edge, and
  RDF 1.2 attaches arbitrary graphs of provenance and evidence through reifiers.
- **Definitions live beside the data.** Relational and property-graph databases keep domain
  meaning mostly in application code and documentation. RDF stores schemas, vocabularies,
  and axioms as triples alongside the data, so the same query can inspect them, the same
  commit can version them, and the same agent can read them.

Relational tables remain the best choice for uniform records under a stable schema, and
property graphs stay convenient when a single application owns its data. RDF earns its keep
when knowledge crosses system boundaries, accumulates provenance from multiple sources, or
depends on machine-checkable definitions.

## Go deeper in Sparkles

- [RDF 1.2 and result formats](../querying/formats-and-tooling.md#rdf-12-and-result-formats)
  lists the serialization formats Sparkles reads and writes.
- [Loading data](../storage/README.md#loading-data) covers bulk loading and declarative
  mappings from CSV, JSON, Parquet, and SQLite.
- [Versioning and history](../storage/versioning.md) explains commits, snapshots, diffs, and
  [branches](../storage/versioning.md#branches-and-merges) across a whole dataset.
- [Terms and indexes](../CONCEPTS.md#terms-and-indexes) explains how Sparkles encodes IRIs,
  literals, and triple terms into compact sorted 64-bit IDs on disk.
- [Explore](../visualization/explore-and-query.md#explore) visualizes a resource and its
  connected neighborhood in the browser.

Next, [query and update the graph with SPARQL](sparql.md).

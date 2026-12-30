---
description: Learn how RDF merges facts across independent sources using global IRI identifiers, subject-predicate-object triples, typed literals, blank nodes, Turtle syntax, and named graphs.
---

# Graphs, IRIs, and triples

Merging facts from independently authored datasets fails when each source relies on local keys (`id = 42` means one entity in one store and a different entity in another) and fixed table schemas that require migrations whenever a new attribute or relationship appears. Without shared global identifiers and a uniform statement model, integrating two vocabularies turns into brittle key-translation tables and ad-hoc merge scripts.

The **Resource Description Framework (RDF)** ([W3C RDF 1.2 Concepts](https://www.w3.org/TR/rdf12-concepts/)) solves cross-source graph integration by representing every fact as a directed, labeled edge built from globally scoped identifiers, typed literals, existential blank nodes, and named graphs. Merging two RDF graphs renames their blank nodes apart before taking the set union, as defined in [W3C RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/), while named graphs keep distinct sources isolated inside one dataset. Throughout these guides, those primitives model an operations knowledge graph linking services, data stores, and an isolated telemetry feed.

## Global identity and IRIs

Local primary keys fail across system boundaries because two independent databases assign the same integer or short string to different entities. Calling a service `"billing"` in a catalog and `"billing-api"` in telemetry leaves no mechanical way to tell whether two records describe one system or two.

RDF replaces local keys with **IRIs** (Internationalized Resource Identifiers), a Unicode generalization of URIs defined by [RFC 3987](https://www.rfc-editor.org/rfc/rfc3987). DNS domains are delegated globally, and Uniform Resource Names (URNs) are standardized as persistent, location-independent identifiers in [RFC 8141](https://www.rfc-editor.org/rfc/rfc8141), so teams minting identifiers within their own delegated domains or URN namespaces avoid accidental collisions without central coordination.

- **Opaque names:** an RDF processor treats `<https://ops.example/billing-api>` as an identifier string for equality comparison. Loading or querying RDF never performs an HTTP request to fetch a web page for an IRI (dereference it).
- **IRIs as edge labels:** relationships carry IRIs in the same way entities do. Because `<https://ops.example/dependsOn>` is an IRI, another graph can attach human labels, documentation, or logical rules directly to the relationship itself.

## Triples and directed labeled graphs

Every atomic fact in RDF is a **triple** `(subject, predicate, object)` representing one directed, labeled edge from a source node to a target node or value.

```mermaid
flowchart LR
    subj["Subject<br/>(Source Node)"] -->|"Predicate<br/>(Edge Label IRI)"| obj["Object<br/>(Target Node or Value)"]
```

An **RDF graph** is a mathematical **set** of triples. Being a set carries two immediate consequences: triples have no intrinsic row order, and asserting the same triple twice produces the same graph with no duplicate edges.

Written without any syntactic shorthand (a line-oriented format called **[N-Triples](https://www.w3.org/TR/rdf12-n-triples/)**), three facts about an operations catalog take three period-terminated lines:

```turtle
<https://ops.example/checkout> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <https://ops.example/Service> .
<https://ops.example/checkout> <https://ops.example/dependsOn> <https://ops.example/billing-api> .
<https://ops.example/billing-api> <https://ops.example/dependsOn> <https://ops.example/ledger-db> .
```

The object of the second triple and the subject of the third triple are the same IRI, `<https://ops.example/billing-api>`. That shared identifier joins the two independent lines into a single two-hop path without foreign keys or join tables.

Because graphs are sets of globally named edges, merging two RDF graphs whose publishers share IRIs is plain **set union** (up to blank-node renaming, defined below). If a security team publishes a separate file classifying `<https://ops.example/ledger-db>` as a PII (personally identifiable information) store, taking the union of both files attaches the new classification directly to the existing node without altering any table definition.

## Graph databases, ontologies, and knowledge graphs

Engineering teams frequently use the terms *graph database*, *ontology*, and *knowledge graph* interchangeably, although each names a separate architectural concept.

| Concept | Role | Contents |
|---|---|---|
| Graph database | Storage and query engine handling indexes, transactions, and path traversal. | Stores and traverses edges efficiently without knowing what domain concepts mean. |
| Ontology | Formal, reusable, machine-readable model of a domain. | Defines classes, properties, and optional logical axioms (such as Web Ontology Language disjointness) independently of any single dataset. |
| Knowledge graph | Graph of real-world facts linking entities and relationships across sources. | Holds instances, relationships, and optional provenance or schema terms; often paired with ontologies and hosted in a graph database. |

A knowledge graph does not require a formal ontology or a dedicated graph database, though production systems often combine all three. A **graph database** stores triples and runs queries, **ontologies** define shared meaning, and a **knowledge graph** holds domain facts. When a **reasoner** (software that computes implied facts, class hierarchies, and contradictions from data and ontology rules) is enabled, queries read asserted and inferred edges together.

In the operations catalog, the triples linking checkout, billing API, and the customer ledger form a knowledge graph. Paired with an ontology and a reasoner inside a graph database, they derive policy classifications. For a full survey of knowledge graph models, reasoning, and architectures, see [Hogan et al., *Knowledge Graphs*](https://arxiv.org/abs/2003.02320).

### Labeled property graphs vs. RDF graphs

Many graph databases use a **labeled property graph (LPG)** model, attaching key-value maps directly to nodes and edges. That layout makes local traversals and edge attributes concise, while scoping IDs, labels, and property keys to one store unless teams agree on external naming conventions.

RDF graphs identify named entities and relationships with global IRIs and allow unnamed nodes via blank nodes. This gives RDF standard merge semantics across independent sources (renaming blank nodes apart before union) alongside formal logical semantics.

### Application object models vs. formal ontologies

Some enterprise platforms call an application object layer an *ontology* when it maps relational tables to typed objects, links, and actions. Those layers enforce closed-world schemas tied to one platform's tables. A formal Semantic Web ontology written in [RDF Schema](https://www.w3.org/TR/rdf12-schema/) (RDFS) or the [Web Ontology Language](https://www.w3.org/TR/owl2-overview/) (OWL 2) is a portable logical theory whose implied facts (entailments) and consistency rules any compliant reasoner can check. That reasoning holds even when data is incomplete under the open-world assumption, which treats unstated facts as unknown instead of false ([Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md)).

## RDF 1.2 term kinds

RDF defines four disjoint kinds of terms that can occupy triple positions, with strict positional rules:

- **Subject position:** only an IRI or a blank node. A scalar value like `"Checkout API"` cannot be the subject of an RDF triple.
- **Predicate position:** only an IRI. Relationships always have global names.
- **Object position:** any of the four term kinds: an IRI, a literal, a blank node, or (in RDF 1.2) a triple term.

### IRIs

An IRI names a persistent resource that other graphs, queries, or external systems reference. Entities (`<https://ops.example/checkout>`, abbreviated `ops:checkout` once a namespace prefix is declared in Turtle below), classes (`ops:Service`), predicates (`ops:dependsOn`), and datatypes all use IRIs.

### Typed and language-tagged literals

A **literal** represents a scalar value such as text, a number, a boolean, or a calendar date. Every literal consists of a **lexical form** (a Unicode string) paired with a **datatype IRI** (commonly from [XML Schema Datatypes](https://www.w3.org/TR/xmlschema11-2/) `xsd:` or RDF core, though any IRI may identify a datatype):

- **Plain strings:** `"Sunday"` has datatype `xsd:string`.
- **Language-tagged strings:** `"Checkout API"@en` carries a [BCP 47](https://www.rfc-editor.org/info/bcp47) language tag (a standard language code like en for English) with datatype `rdf:langString`. RDF 1.2 adds directional language strings (such as right-to-left Arabic tags with datatype `rdf:dirLangString`) for bidirectional text.
- **Explicit typed literals:** `"2026-09-15"^^xsd:date` and `"2026-09-15T12:00:00Z"^^xsd:dateTime` bind a lexical string to a formal value space (the actual typed values those strings represent, such as calendar dates or numbers).

Separating lexical form from value space explains a subtle property of RDF literals: distinct lexical strings can denote the same typed value during query comparisons while remaining distinct RDF terms inside a graph.

> **Check your intuition:** Can a single RDF graph contain both `"1"^^xsd:integer` and `"01"^^xsd:integer` as objects of the same predicate on one subject?

<details>
<summary>Reveal answer</summary>

Yes. An RDF graph is a set of triples, and those two literals are distinct RDF terms with different lexical forms, so both triples coexist in the graph even though query filters compare them as equal integers in the numeric value space.

</details>

### Existential blank nodes

A **blank node** is an unnamed node scoped to an RDF dataset. A single blank node can appear across multiple graphs within the same dataset, though it has no global identity outside that dataset. Engineers arriving from SQL often mistake a blank node for an auto-increment primary key, which leads to broken data designs.

In [RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/), a blank node is an **existentially quantified variable** ($\exists x$): writing a blank node asserts "there exists some entity with these properties" without assigning it a global name. Consider a recurring maintenance window attached to the checkout service:

```turtle
PREFIX ops: <https://ops.example/>

ops:checkout ops:maintenanceWindow _:win1 .
_:win1 ops:weekday "Sunday" .
_:win1 ops:durationMinutes 30 .
```

The label `_:win1` is a serialization handle scoped to one parsed document or dataset (inside a single TriG multi-graph dataset file, introduced below, the same label can span graphs within that dataset, whereas separate files never share blank nodes). Existential semantics govern how blank nodes behave across files:

- **No cross-file identity:** if two separate files both use the label `_:win1`, parsing and merging them renames their labels apart (standardizing them apart) so they denote two distinct nodes. Re-loading the same file twice mints fresh blank nodes each time instead of updating the original node.
- **No external references:** another system cannot point to a blank node from outside the dataset, because it has no global IRI.

Blank nodes fit small, self-contained composite structures (such as an address record, a maintenance window, or an anonymous OWL class expression) that no outside graph needs to reference. Mint a stable IRI for any entity that another query, feed, or audit log will link to later.

> **Check your intuition:** Suppose two separate Turtle files both define a maintenance window using the label `_:win1` and are loaded into the same dataset. Do their triples merge onto one node?

<details>
<summary>Reveal answer</summary>

No. Blank-node labels are existential placeholders scoped to one parsed document or dataset. Parsing and merging two separate files standardizes their labels apart so they denote two distinct nodes; cross-file merging always requires a shared IRI.

</details>

### Triple terms

RDF 1.2 introduces a fourth term kind, the **triple term** `<<( s p o )>>`, which encapsulates an entire triple as an atomic value in object position. Triple terms allow a graph to attach provenance, citations, and timestamps to individual edges, which [RDF 1.2, provenance, and time](statements-and-provenance.md) develops in full.

## Turtle syntax

Writing full angle-bracket IRIs on every line obscures the structure of a graph. **[Turtle](https://www.w3.org/TR/rdf12-turtle/)** (Terse RDF Triple Language) is the standard human-readable RDF syntax. Every Turtle shorthand expands into ordinary triples without changing the underlying graph.

### Prefix declarations

A `PREFIX` directive binds a short alias to a namespace IRI. When the parser reads `ops:checkout`, it joins the namespace `<https://ops.example/>` with the local name to produce `<https://ops.example/checkout>`.

Older Turtle documents declare prefixes with `@prefix ops: <https://ops.example/> .`, which has the same meaning.

### Punctuation and inline blank nodes

Turtle abbreviates repeated subjects, predicates, and anonymous nodes:

- **Class membership shorthand (`a`):** `a` expands directly to `rdf:type` (`<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>`).
- **Predicate lists (`;`):** a semicolon finishes one predicate-object pair and keeps the same subject for the next pair.
- **Object lists (`,`):** a comma finishes one object and keeps both the subject and predicate for the next object.
- **Scalar shortcuts:** unquoted numeric and boolean tokens expand to typed literals (`30` becomes an integer, `99.95` a decimal, and `true` a boolean under the `xsd:` namespace).
- **Blank-node brackets (`[ ... ]`):** square brackets allocate an anonymous blank node and list its outgoing edges inline.

Applying all five rules turns a dozen N-Triples lines into a concise Turtle block:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:checkout a ops:Service ;
    rdfs:label "Checkout API"@en , "API de paiement"@fr ;
    ops:sloTarget 99.95 ;
    ops:maintenanceWindow [ ops:weekday "Sunday" ; ops:durationMinutes 30 ] ;
    ops:dependsOn ops:billing-api , ops:session-cache .

ops:billing-api a ops:Service ;
    ops:dependsOn ops:ledger-db .

ops:ledger-db a ops:PiiStore .
```

The shared IRIs `ops:billing-api` and `ops:ledger-db` connect the three blocks into one directed graph (labels and maintenance window omitted):

```mermaid
flowchart TD
    checkout["ops:checkout"] -->|"rdf:type"| service["ops:Service"]
    checkout -->|"ops:dependsOn"| billing["ops:billing-api"]
    checkout -->|"ops:dependsOn"| cache["ops:session-cache"]
    billing -->|"rdf:type"| service
    billing -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    ledger -->|"rdf:type"| pii["ops:PiiStore"]
```

## Named graphs, quads, and datasets

A single flat set of triples breaks down as soon as a store ingests multiple sources with different trust levels or refresh cadences. If a curated service catalog and an automated telemetry feed land in the same set, dropping or replacing the telemetry feed requires tracking which individual triples came from telemetry, and queries cannot easily distinguish curated policy from observed runtime links.

RDF solves source isolation by grouping graphs into an **RDF dataset**:

- **Default graph:** one unnamed graph present in every dataset.
- **Named graphs:** zero or more pairs `(name, graph)`, where the graph name is an IRI (or blank node) identifying a source, ingestion batch, or security boundary.

Recording which graph holds a triple extends `(subject, predicate, object)` into a four-tuple `(graph, subject, predicate, object)` called a **quad**, serialized line by line in [N-Quads](https://www.w3.org/TR/rdf12-n-quads/). Within a single dataset, two named graphs can assert facts about the same IRI without collapsing into one source, and replacing an upstream feed means replacing one named graph.

```mermaid
flowchart TD
    subgraph defaultGraph["Default graph (curated catalog)"]
        direction TB
        rw["ops:refund-worker"] -->|"ops:dependsOn"| pg["ops:payments-gateway"]
        co["ops:checkout"] -->|"ops:dependsOn"| ba["ops:billing-api"]
        ba -->|"ops:dependsOn"| ld["ops:ledger-db"]
    end
    subgraph telemetryGraph["Named graph: ops:telemetry-feed"]
        direction TB
        pg2["ops:payments-gateway"] -->|"owl:sameAs"| ba2["ops:billing-api"]
        inc["ops:inc-408"] -->|"ops:affects"| ba2
    end
    defaultGraph ~~~ telemetryGraph
```

**[TriG](https://www.w3.org/TR/rdf12-trig/)** extends Turtle with `GRAPH` blocks so one file populates both the default graph and named graphs.

The operations dataset (`ops-catalog.trig`) below is the shared running example across the foundational guides:

- **Default graph:** records four services (checkout, billing API, refund worker, and status page) with owners, service-level objective (SLO) targets, and runbooks, plus a customer ledger PII store and a session cache. `ops:refund-worker` depends on `ops:payments-gateway` and intentionally omits a runbook.
- **Named graph (`ops:telemetry-feed`):** equates `ops:payments-gateway` to `ops:billing-api` as two names for the same service using OWL's `owl:sameAs` ([Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md)) and records an incident affecting the billing API.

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

Save this file as `ops-catalog.trig` to follow along with the examples in the remaining guides.

## Standard vocabularies

Global IRIs prevent accidental collisions, while shared **vocabularies** create intentional convergence. When independent publishers reuse standard predicates for labels, types, dates, and sources, generic browsers, search engines, and reasoners interpret new datasets without custom field mappings.

| Prefix | Standard | Purpose |
|---|---|---|
| `rdf:` | [RDF 1.2 Concepts](https://www.w3.org/TR/rdf12-concepts/) | Type membership, triple reification, and language-string datatypes. |
| `rdfs:` | [RDF 1.2 Schema](https://www.w3.org/TR/rdf12-schema/) | Human labels, comments, class hierarchies, and predicate domains and ranges. |
| `xsd:` | [XML Schema Datatypes](https://www.w3.org/TR/xmlschema11-2/) | Numeric, boolean, string, date, and timestamp value spaces. |
| `skos:` | [SKOS](https://www.w3.org/TR/skos-reference/) (Simple Knowledge Organization System) | Editorial taxonomies, preferred terms, synonyms, and concept schemes. |
| `dcterms:` | [DCMI Metadata Terms](https://www.dublincore.org/specifications/dublin-core/dcmi-terms/) | Document titles, creators, creation dates, and source references. |
| `prov:` | [PROV-O](https://www.w3.org/TR/prov-o/) (Provenance Ontology) | Provenance links between claims, source documents, activities, and agents. |

## Relational tables, property graphs, and RDF

Each data model makes different structural tradeoffs:

- **Global identity:** relational tables and labeled property graphs rely on database-local keys, whereas RDF assigns global IRIs so separate stores merge by set union without key translation.
- **Schema evolution:** adding a new edge kind in SQL requires Data Definition Language (DDL) migrations and join tables, whereas RDF adds triples with a new predicate IRI immediately.
- **Edge metadata:** relational schemas isolate edge attributes in bridge tables and property graphs attach flat key-value maps to edges, whereas RDF 1.2 attaches arbitrary nested graphs to statements through reifiers (nodes representing individual statements, covered in [RDF 1.2, provenance, and time](statements-and-provenance.md)).
- **Co-located definitions:** RDF represents vocabularies, ontology axioms, and validation shapes in the same triple model as instance data, so queries inspect schemas and data together.

Relational tables fit uniform transactional records under one application schema. Property graphs fit single-database traversals that never merge across organizations. RDF fits knowledge that crosses team or vendor boundaries, carries provenance, or depends on shared formal definitions.

Together, these primitives build the base operations dataset (`ops-catalog.trig`). Global IRIs connect services to databases without join keys, typed literals preserve dates and SLO numbers, a blank node groups the maintenance window, and `ops:telemetry-feed` separates runtime aliases and incidents from the curated catalog.

## In Sparkles

Sparkles stores RDF 1.2 quads in compressed sorted permutation indexes and parses Turtle, TriG, N-Triples, N-Quads, [RDF/XML](https://www.w3.org/TR/rdf12-xml/) (XML syntax for RDF), and [JSON-LD](https://www.w3.org/TR/json-ld11/) (JSON Linked Data syntax) directly. Load `ops-catalog.trig` into a local store directory to run the examples across the foundational guides:

```sh
sparkles load --create --store ./ops-book ops-catalog.trig
```

For bulk loading, tabular mappings from CSV, JSON, and Parquet, and serialization formats, see [Storage, loading, and mappings](../features/storage-and-loading.md).

Continue to [RDF 1.2, provenance, and time](statements-and-provenance.md) to attach sources, audit reviews, and validity intervals directly to individual triples.

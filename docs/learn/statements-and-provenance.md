---
description: Learn RDF 1.2 statement metadata from first principles, covering edge provenance limits, classic reification, triple terms, reifiers, annotation syntax, PROV-O, and bitemporal modeling.
---

# 2. RDF 1.2, provenance, and time

Plain triples record what a graph asserts right now, with no place to say who stated a fact, which document backed it, or when it held in the world. Unlike relational audit tables or property-graph edge maps that separate metadata from the core model, RDF 1.2 embeds provenance directly inside the graph. By the end of this chapter, the `ops:billing-api` dependency from [Chapter 1](rdf-graphs.md)'s operations catalog (`ops-catalog.trig`) carries an auditable architecture review, and service ownership changes retain full bitemporal history without breaking live queries.

## The edge-metadata problem

A binary relation `(subject, predicate, object)` has three slots and no fourth slot for edge attributes. Two intuitive workarounds break down quickly:

- **Attaching metadata to the subject:** adding `ops:billing-api ops:verifiedOn "2026-09-15"^^xsd:date` fails as soon as `ops:billing-api` has two outgoing dependencies verified on different dates. There is no link connecting the date to the specific edge `ops:dependsOn ops:ledger-db`.
- **One named graph per triple:** wrapping every individual edge in its own singleton named graph works in theory, yet named graphs are already needed to partition ingestion feeds, security boundaries, and bulk replacements. Minting millions of one-triple graphs fragments graph management and mixes feed provenance with per-claim audit metadata.

An RDF graph therefore needs a first-class mechanism for making **statements about statements** inside a graph.

## Classic RDF reification and its limits

RDF 1.0 introduced **standard reification**, which represents a statement as an intermediate resource of type `rdf:Statement` with three structural edges pointing to its subject, predicate, and object. Recording that an architecture review (`ops:review-42`) verified the billing API's dependency on the ledger database from a design document (using `prov:wasDerivedFrom` from W3C PROV-O) takes seven triples:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db .

ops:review-42 a rdf:Statement ;
    rdf:subject ops:billing-api ;
    rdf:predicate ops:dependsOn ;
    rdf:object ops:ledger-db ;
    prov:wasDerivedFrom ops:arch-doc-42 ;
    ops:verifiedOn "2026-09-15"^^xsd:date .
```

Classic reification solves the addressing problem at a high structural cost:

- **Four-triple structural overhead:** reifying one statement requires four structural triples (`rdf:type`, `rdf:subject`, `rdf:predicate`, and `rdf:object`) on top of the asserted base triple (five triples total when asserted, or four for the reification quad alone) before attaching a single provenance attribute.
- **No structural integrity:** standard RDF imposes no constraint guaranteeing that an `rdf:Statement` node has exactly one subject, one predicate, and one object. Malformed graphs can omit a component or attach two conflicting `rdf:object` edges to one statement node.
- **Expensive query joins:** finding metadata for a dependency requires a four-way self-join matching the statement node's type and three component edges alongside the base triple.

## RDF 1.2 triple terms and reifiers

[W3C RDF 1.2 Concepts](https://www.w3.org/TR/rdf12-concepts/) resolves classic reification's bloat and fragility by introducing two complementary primitives: **triple terms** and **reifiers**.

### Triple terms

A **triple term**, written `<<( s p o )>>`, promotes an entire triple into an atomic RDF term that can appear in **object position**. Because a triple term is a single immutable value, it is always complete: it has exactly one subject, one predicate, and one object, and stores index it as one term ID.

### Reifiers and `rdf:reifies`

A **reifier** is a resource (an IRI or blank node) representing a particular claim, occurrence, review, or citation. The built-in predicate `rdf:reifies` links a reifier to the triple term it describes:

```mermaid
flowchart TD
    reifier["Reifier<br/>(ops:review-42)"] -->|"rdf:reifies"| term["<<( ops:billing-api<br/>ops:dependsOn<br/>ops:ledger-db )>>"]
    reifier -->|"prov:wasDerivedFrom"| doc["ops:arch-doc-42"]
    reifier -->|"ops:verifiedOn"| dt["2026-09-15<br/>(xsd:date)"]
```

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db .

ops:review-42 rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>> ;
    prov:wasDerivedFrom ops:arch-doc-42 ;
    ops:verifiedOn "2026-09-15"^^xsd:date .
```

Separating the **reifier** from the **triple term** prevents metadata conflation. Suppose a second audit (`ops:review-57`) verifies the exact same dependency edge a month later from a different ticket. If metadata were attached directly to the triple term itself, both sources and both verification dates would pool on one node, making it impossible to tell which ticket corresponded to which date. With distinct reifiers pointing to the same triple term, `ops:review-42` and `ops:review-57` preserve two independent provenance records cleanly.

### Asserted vs. unasserted claims

Writing a `rdf:reifies` triple does **not** assert the embedded triple as true in the graph. The asserted edge `ops:billing-api ops:dependsOn ops:ledger-db .` and the reification triple `ops:review-42 rdf:reifies <<( ... )>> .` are logically independent.

This separation solves a recurring knowledge-graph problem: recording disputed, proposed, or retired claims without polluting live queries. When `ops:billing-api` later migrates off `ops:ledger-db`, removing the single asserted triple immediately removes the service from active dependency queries, while `ops:review-42` stays intact as historical evidence that the dependency once passed review.

> **Check your intuition:** Suppose a dataset contains only `ops:review-42 rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>>` and its PROV-O metadata, with no standalone triple for the dependency itself. Does a query for `ops:billing-api ops:dependsOn ?dep` return `ops:ledger-db`?
>
> **Answer:** No. Reifying a triple term describes a statement without asserting it as true. Removing an asserted edge hides it from live dependency queries while keeping `ops:review-42` intact as historical provenance.

## Turtle 1.2 annotation syntax

When a graph asserts a triple and attaches provenance to it at the same time, repeating the subject, predicate, and object inside `<<( ... )>>` is verbose. [Turtle 1.2](https://www.w3.org/TR/rdf12-turtle/) defines **annotation syntax** using `{| ... |}` directly after the object:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

The parser expands that block mechanically into four ordinary triples: the asserted base triple, a fresh blank-node reifier linked via `rdf:reifies` to the triple term, and the two annotation triples on that reifier.

An anonymous blank-node reifier works for read-only metadata, while an explicit IRI reifier (written with `~` before the annotation block) lets later claims cite, audit, or supersede that exact claim:

```turtle
ops:billing-api ops:dependsOn ops:ledger-db ~ ops:review-42
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

## Source provenance with PROV-O

The W3C **[PROV-O](https://www.w3.org/TR/prov-o/)** ontology (`http://www.w3.org/ns/prov#`) defines a standard vocabulary for provenance centered on three classes: **entities** (artifacts or claims), **activities** (reviews, pipelines, or migrations), and **agents** (people, teams, or automated services). Five PROV-O predicates give reifiers interoperable audit trails:

- **Source derivation (`prov:wasDerivedFrom`):** connects a claim reifier to the document, ticket, or text passage supporting it.
- **Attribution (`prov:wasAttributedTo`):** identifies the human author, team, or automated pipeline that produced the claim.
- **Generation time (`prov:generatedAtTime`):** timestamps when the claim was created or recorded.
- **Invalidation time (`prov:invalidatedAtTime`):** timestamps when the claim ceased to be active.
- **Revision lineage (`prov:wasRevisionOf`):** chains a replacement claim back to the earlier claim it superseded.

When ownership of `ops:billing-api` transfers from its previous owner (`ops:team-core`) to `ops:team-payments`, the graph withdraws the old asserted triple. It then stamps the retired claim (backed by an earlier runbook) as invalidated and asserts the replacement claim (backed by a change ticket) linked back via `prov:wasRevisionOf`:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:claim-1 rdf:reifies <<( ops:billing-api ops:owner ops:team-core )>> ;
    prov:wasDerivedFrom ops:runbook-v1 ;
    prov:invalidatedAtTime "2026-09-10T09:00:00Z"^^xsd:dateTime .

ops:billing-api ops:owner ops:team-payments ~ ops:claim-2
    {| prov:wasDerivedFrom ops:ticket-814 ;
       prov:wasRevisionOf ops:claim-1 ;
       prov:generatedAtTime "2026-09-10T09:00:00Z"^^xsd:dateTime |} .
```

Live queries for `ops:billing-api ops:owner ?team` match only `ops:team-payments` because `ops:claim-1` is unasserted, while audit queries follow `prov:wasRevisionOf` to reconstruct the full ownership history.

## Valid time and transaction time

Time-varying knowledge graphs move along two orthogonal axes. Collapsing them into one `updatedAt` timestamp breaks retroactive corrections and compliance audits.

| Dimension | Question answered | Mutability |
|---|---|---|
| Transaction time | What did the database know at commit `T`? | Monotonic and append-only; never backdated. |
| Valid time | When did the fact hold in the real world? | Editable retroactively as corrections arrive. |

Consider an ownership transfer that took effect on Monday morning (`2026-09-07T00:00:00Z`), though an engineer did not record the change in the catalog until Tuesday afternoon (`2026-09-08T14:00:00Z`).

- **Audit question (transaction time):** "Who did the deployment gate believe owned `ops:billing-api` on Monday at noon?" Answer: `ops:team-core`, because the Tuesday commit had not happened yet.
- **Domain question (valid time):** "Given everything known today, who owned `ops:billing-api` on Monday at noon?" Answer: `ops:team-payments`, because the backdated valid-time interval starts on Monday.

```mermaid
flowchart LR
    subgraph tx["Transaction time (store commits)"]
        c1["Commit 1 (Mon): team-core"] --> c2["Commit 2 (Tue): correction recorded"]
    end
    subgraph vt["Valid time (real-world intervals)"]
        v1["[2026-01-01, 2026-09-07): team-core"] --> v2["[2026-09-07, unbounded): team-payments"]
    end
```

Modeling valid time in RDF attaches explicit start and end timestamps to claim reifiers using **half-open intervals** `[validFrom, validUntil)` with explicit UTC offsets. Half-open intervals prevent boundary ambiguity when consecutive states meet at the exact transition instant (`2026-09-07T00:00:00Z` belongs solely to the new interval). For domains requiring structured temporal entities and Allen interval relations such as overlap or containment, the W3C [Time Ontology in OWL (OWL-Time)](https://www.w3.org/TR/owl-time/) provides standard classes and properties for instants, intervals, and durations.

Distinguishing an omitted `validUntil` (still open or unbounded) from an explicit unknown marker prevents queries from treating incomplete historical records as active forever.

> **Check your intuition:** Service ownership transfers in reality on Monday, and an engineer records that transfer in the store on Tuesday. Which timeline changes for Monday at noon when the Tuesday commit lands, and which timeline still reports the old owner for Monday's automated deployment gate?
>
> **Answer:** Valid time updates retroactively so Tuesday queries over Monday's real-world interval return the new owner. Transaction time stays append-only, so replaying Monday's store commit still returns the old owner that Monday's deployment gate observed.

Re-integrated into the operations dataset, RDF 1.2 turns the plain dependency catalog from Chapter 1 into an auditable record: active edges answer operational queries directly, `ops:review-42` cites `ops:arch-doc-42` on the ledger dependency, retired ownership claims remain inspectable via `rdf:reifies`, and separate timelines distinguish store commits from real-world effective dates.

## In Sparkles

Sparkles indexes RDF 1.2 triple terms natively in its dictionary and supports Turtle 1.2, TriG 1.2, N-Triples 1.2, and N-Quads 1.2 alongside SPARQL 1.2 annotation queries. Every write that changes the dataset creates an immutable transaction-time commit (no-op writes create no commit), and queries can replay retained commit history by revision or branch while PROV-O reifiers and valid-time intervals live inside the graph itself.

See [Versions and branches](../features/versions-and-branches.md) for transaction-time snapshots, diffs, and branch isolation, and [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md) for PROV-O claim pipelines and valid-time projections.

Continue to [Chapter 3: Querying and updating with SPARQL](sparql.md) to match graph patterns, traverse variable-depth paths, query RDF 1.2 annotations, and apply atomic updates.

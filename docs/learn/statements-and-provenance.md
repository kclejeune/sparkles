---
description: Learn RDF 1.2 statement metadata from first principles, covering edge provenance limits, classic reification, triple terms, reifiers, annotation syntax, PROV-O, and bitemporal modeling.
---

# 2. RDF 1.2, provenance, and time

Graph assertions do not carry individual or entity provenance, nor do they include temporal specificity. Conversely, relational audit tables or property-graph edge maps separate metadata from the core model, whereas RDF 1.2 embeds provenance directly within the graph. Applied to the operations catalog (`ops-catalog.trig`) from [Chapter 1](rdf-graphs.md), RDF 1.2 triple terms, PROV-O reifiers, and bitemporal intervals attach auditable architecture reviews to `ops:billing-api` dependencies and preserve ownership history without altering live queries.

## Per-edge metadata limits

A triple `(subject, predicate, object)` provides three positions and omits edge attributes. Plain-RDF workarounds fail once multiple feeds share a subject:

- **Subject-attached metadata:** adding `ops:billing-api ops:verifiedOn "2026-09-15"^^xsd:date` breaks once `ops:billing-api` has two dependencies verified on different dates. Nothing binds the date to the specific edge `ops:dependsOn ops:ledger-db`.
- **One named graph per triple:** isolating each edge in a singleton named graph works syntactically, yet named graphs already partition ingestion feeds, security boundaries, and bulk replacements. Minting millions of single-triple graphs fragments graph management and conflates feed provenance with per-claim audit metadata.

When `ops:billing-api` depends on both `ops:ledger-db` and `ops:auth-svc`, verification dates attached to the subject share no link to either dependency:

```mermaid
flowchart TD
    billing["ops:billing-api"] -->|"ops:dependsOn"| ledger["ops:ledger-db"]
    billing -->|"ops:dependsOn"| auth["ops:auth-svc"]
    billing -->|"ops:verifiedOn"| d1["2026-09-15 (xsd:date)"]
    billing -->|"ops:verifiedOn"| d2["2026-10-01 (xsd:date)"]
    ledger -.- ambig(["No edge link: which date verified which dependency?"])
    auth -.- ambig
    d1 -.- ambig
    d2 -.- ambig
```

Every outgoing edge shares the same subject node, so a query cannot determine whether `2026-09-15` verified `ops:ledger-db` or `ops:auth-svc`. RDF requires a direct representation for **statements about statements** within the graph.

## Classic RDF reification

RDF 1.0 **standard reification** models a statement as an intermediate `rdf:Statement` resource with three structural edges pointing to its subject, predicate, and object. Recording that architecture review `ops:review-42` verified the billing API's dependency on the ledger database from a design document (via `prov:wasDerivedFrom` from W3C PROV-O) takes seven triples:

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

Before recording any provenance attribute, classic reification introduces four structural edges alongside the asserted dependency:

```mermaid
flowchart TD
    review["ops:review-42"] -->|"rdf:type"| stmt["rdf:Statement"]
    review -->|"rdf:predicate"| pred["ops:dependsOn"]
    review -->|"rdf:subject"| subj["ops:billing-api"]
    review -->|"rdf:object"| obj["ops:ledger-db"]
    subgraph base["Asserted triple"]
        subj -->|"ops:dependsOn"| obj
    end
```

Classic reification imposes structural and query penalties:

- **Four-triple overhead:** reifying one statement adds four structural triples (`rdf:type`, `rdf:subject`, `rdf:predicate`, `rdf:object`) beside the asserted edge (five triples when asserted, four for the reification quad alone) before storing any provenance attribute.
- **No structural integrity:** standard RDF does not guarantee that an `rdf:Statement` node carries exactly one subject, predicate, and object. Malformed graphs can omit a component or attach conflicting `rdf:object` edges to one statement node.
- **Four-way query joins:** retrieving metadata for an edge requires joining the statement node's type and three component edges alongside the base triple.

## RDF 1.2 triple terms and reifiers

[W3C RDF 1.2 Concepts](https://www.w3.org/TR/rdf12-concepts/) replaces classic reification's four-triple pattern with **triple terms** and **reifiers**, while retaining legacy `rdf:Statement` for compatibility.

### Triple terms

A **triple term**, written `<<( s p o )>>`, promotes a triple into an atomic RDF term valid in **object position**. As an immutable value, every triple term is structurally complete with one subject, one predicate, and one object, and stores index it under one term ID.

### Reifiers and `rdf:reifies`

A **reifier** is an IRI or blank node denoting a specific claim, review, occurrence, or citation. The predicate `rdf:reifies` links a reifier to a triple term, replacing classic reification's four structural edges with one:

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

Separating the **reifier** from the **triple term** prevents metadata conflation. When a second audit (`ops:review-57`) verifies the same dependency from a separate ticket (`ops:ticket-903`), each reifier links to the shared triple term via `rdf:reifies` while retaining its own source and date:

```mermaid
flowchart TD
    subgraph review1["First review"]
        r1["ops:review-42 (reifier)"] -->|"prov:wasDerivedFrom"| doc1["ops:arch-doc-42"]
        r1 -->|"ops:verifiedOn"| dt1["2026-09-15 (xsd:date)"]
    end
    subgraph review2["Second review"]
        r2["ops:review-57 (reifier)"] -->|"prov:wasDerivedFrom"| doc2["ops:ticket-903"]
        r2 -->|"ops:verifiedOn"| dt2["2026-10-15 (xsd:date)"]
    end
    r1 -->|"rdf:reifies"| term["<<( ops:billing-api ops:dependsOn ops:ledger-db )>>"]
    r2 -->|"rdf:reifies"| term
```

Attaching attributes directly to the triple term would merge both sources and dates onto one node, erasing which document backed which date. Distinct reifiers isolate the two audit records while referencing the same statement.

### Asserted vs. unasserted claims

An `rdf:reifies` triple does **not** assert its embedded triple in the graph. The asserted edge `ops:billing-api ops:dependsOn ops:ledger-db .` and the reification triple `ops:review-42 rdf:reifies <<( ... )>> .` are logically independent.

That separation lets a graph store disputed, proposed, or retired claims without polluting live queries. When `ops:billing-api` migrates off `ops:ledger-db`, deleting the asserted triple excludes the dependency from active queries while preserving `ops:review-42` as audit history.

> **Check your intuition:** A dataset contains `ops:review-42 rdf:reifies <<( ops:billing-api ops:dependsOn ops:ledger-db )>>` and its PROV-O metadata, with no standalone triple for the dependency. Does a query for `ops:billing-api ops:dependsOn ?dep` return `ops:ledger-db`?
>
> **Answer:** No. Reifying a triple term references a statement without asserting it. Deleting the asserted edge removes it from live dependency queries while keeping `ops:review-42` intact as historical provenance.

## Turtle 1.2 annotation syntax

Asserting a triple and annotating it simultaneously makes repeating its terms inside `<<( ... )>>` redundant. [Turtle 1.2](https://www.w3.org/TR/rdf12-turtle/) adds **annotation syntax** (`{| ... |}`) directly after the object:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

The parser expands that block into four triples: the asserted edge, a blank-node reifier linked to the triple term via `rdf:reifies`, and the two annotation edges on that reifier.

An anonymous blank-node reifier suffices for write-once metadata, whereas an explicit IRI reifier (placed after `~` before `{| ... |}`) allows later statements to cite, audit, or supersede that claim:

```turtle
ops:billing-api ops:dependsOn ops:ledger-db ~ ops:review-42
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

## Source provenance with PROV-O

W3C **[PROV-O](https://www.w3.org/TR/prov-o/)** (`http://www.w3.org/ns/prov#`) models provenance around **entities** (artifacts or claims), **activities** (reviews, pipelines, migrations), and **agents** (people, teams, automated services). Core predicates capture claim audit trails:

- **Source derivation (`prov:wasDerivedFrom`):** links a claim reifier to its supporting document, ticket, or passage.
- **Attribution (`prov:wasAttributedTo`):** identifies the person, team, or pipeline that produced the claim.
- **Generation time (`prov:generatedAtTime`):** records when the claim was created.
- **Invalidation time (`prov:invalidatedAtTime`):** records when the claim ceased to be active.
- **Revision lineage (`prov:wasRevisionOf`):** chains a replacement claim to the claim it superseded.

When ownership of `ops:billing-api` transfers from `ops:team-core` to `ops:team-payments`, the graph retracts the old asserted edge, invalidates the runbook-backed retired claim, and asserts the ticket-backed replacement linked via `prov:wasRevisionOf`:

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

Live queries for `ops:billing-api ops:owner ?team` return only `ops:team-payments` because `ops:claim-1` is unasserted, whereas audit queries traverse `prov:wasRevisionOf` to reconstruct ownership history.

## Valid time and transaction time

Time-varying graphs separate two independent timelines. Collapsing them into one `updatedAt` timestamp breaks retroactive corrections and compliance audits.

| Timeline | Meaning | Mutability |
|---|---|---|
| Transaction time | State recorded in the store at commit `T`. | Monotonic and append-only; never backdated. |
| Valid time | Interval when the fact held in the real world. | Editable retroactively as corrections arrive. |

Suppose an ownership transfer takes effect Monday morning (`2026-09-07T00:00:00Z`), and an engineer records it Tuesday afternoon (`2026-09-08T14:00:00Z`).

- **Audit query (transaction time):** "Which team did the deployment gate see owning `ops:billing-api` at Monday noon?" Answer: `ops:team-core`, because Tuesday's commit did not exist yet.
- **Domain query (valid time):** "Given current knowledge, which team owned `ops:billing-api` at Monday noon?" Answer: `ops:team-payments`, because the backdated valid-time interval begins Monday morning.

![Two-dimensional bitemporal plane plotting valid time against transaction time, showing Monday noon queries returning team-core at Commit 1 and team-payments after Commit 2 backdates the change](../images/learn-bitemporal-plane.svg)

Valid-time modeling attaches start and end timestamps to claim reifiers as **half-open intervals** `[validFrom, validUntil)` with explicit UTC offsets. Half-open bounds eliminate transition ambiguity: `2026-09-07T00:00:00Z` belongs solely to the new interval. When a domain requires structured temporal entities or Allen interval relations such as overlap or containment, W3C [OWL-Time](https://www.w3.org/TR/owl-time/) supplies standard classes and properties for instants, intervals, and durations.

Separating an omitted `validUntil` (open-ended) from an explicit unknown marker keeps queries from treating incomplete historical records as active indefinitely.

> **Check your intuition:** Service ownership changes on Monday, and an engineer commits the update on Tuesday. Which timeline changes for Monday noon once the Tuesday commit lands, and which timeline still returns the prior owner observed by Monday's deployment gate?
>
> **Answer:** Valid time updates retroactively so queries over Monday's real-world interval return the new owner. Transaction time remains append-only, so replaying Monday's store commit returns the prior owner seen by the deployment gate.

With this chapter's additions applied to `ops-catalog.trig`, these mechanisms make the catalog auditable without altering operational reads: active edges answer live queries, `ops:review-42` cites `ops:arch-doc-42` on the ledger dependency, retired ownership claims remain queryable through `rdf:reifies`, and separate timelines isolate store commits from real-world effective dates.

## In Sparkles

Sparkles indexes RDF 1.2 triple terms natively in its dictionary and supports Turtle 1.2, TriG 1.2, N-Triples 1.2, and N-Quads 1.2 alongside SPARQL 1.2 annotation queries. Each mutating write creates an immutable transaction-time commit (no-op writes create no commit), allowing queries to replay retained history by revision or branch while PROV-O reifiers and valid-time intervals live inside the graph.

See [Versions and branches](../features/versions-and-branches.md) for transaction-time snapshots, diffs, and branch isolation, and [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md) for PROV-O claim pipelines and valid-time projections.

Continue to [Chapter 3: Querying and updating with SPARQL](sparql.md) to match graph patterns, traverse variable-depth paths, query RDF 1.2 annotations, and apply atomic updates.

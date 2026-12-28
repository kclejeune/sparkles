---
description: Attach edge metadata, citations, and validity intervals using RDF 1.2 triple terms, reifiers, annotation syntax, PROV-O, and valid-time modeling.
---

# 2. RDF 1.2, provenance, and time

Plain triples state what is true right now, without saying who claimed it, which document backed it, or when it held. When an architecture review verifies that `ops:billing-api` depends on `ops:ledger-db`, attaching the source document and review date to the edge keeps every downstream query and agent answer auditable.

## Triple terms and reifiers

RDF 1.2 introduces **triple terms**, written `<<( s p o )>>`, which place an entire triple in object position. A **reifier** is a node (an IRI or blank node) linked to one or more triple terms via `rdf:reifies`.

```mermaid
flowchart TD
    reifier["Reifier (ops:review-42)"] -->|"rdf:reifies"| term["<<( ops:billing-api ops:dependsOn ops:ledger-db )>>"]
    reifier -->|"prov:wasDerivedFrom"| doc["ops:arch-doc-42"]
    reifier -->|"ops:verifiedOn"| dt["2026-09-15 (xsd:date)"]
```

In Turtle 1.2, an explicit reifier describes a claim independently of whether the underlying triple is currently asserted:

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

Using a distinct reifier per review avoids conflating sources. If a second audit verifies the same dependency a month later from a different ticket, a new reifier (`ops:review-57`) attaches its own date and source to the same triple term without overwriting `ops:review-42`.

### Unasserted claims

Writing a reifier without asserting the base triple records an unverified proposal, a disputed statement, or a retired edge. If `ops:billing-api` migrates off `ops:ledger-db`, deleting the asserted triple leaves `ops:review-42` intact as historical evidence that the dependency was once reviewed without matching ordinary dependency queries.

### Annotation syntax

When a triple is both asserted and annotated at the same time, Turtle 1.2 provides compact annotation braces `{| ... |}` directly after the object:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:billing-api ops:dependsOn ops:ledger-db
    {| prov:wasDerivedFrom ops:arch-doc-42 ;
       ops:verifiedOn "2026-09-15"^^xsd:date |} .
```

That block expands to the exact same four triples as an explicit blank-node reifier: the asserted dependency edge, the `rdf:reifies` link to the triple term, and the two metadata statements. Use an explicit IRI reifier (`~ ops:review-42 {| ... |}`) whenever another graph will reference or supersede that specific claim.

## Source provenance with PROV-O

The W3C **PROV-O** vocabulary (`http://www.w3.org/ns/prov#`) gives reifiers standard provenance predicates understood across tools:

- **Source linkage (`prov:wasDerivedFrom`):** connects a claim reifier to the ticket, document, or transcript passage that supports it.
- **Attribution (`prov:wasAttributedTo`):** identifies the person, service, or agent that asserted the claim.
- **Generation and invalidation (`prov:generatedAtTime`, `prov:invalidatedAtTime`):** stamps when a claim was recorded and when a newer claim superseded it.

In the operations graph, an agent updating service ownership preserves the old claim and points the replacement at it:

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

Because `ops:claim-1` is no longer asserted as a live triple, ownership queries return only `ops:team-payments`, while provenance queries still trace why ownership changed.

## Valid time and transaction time

Graphs change along two independent timelines that need separate representations.

| Dimension | Question answered | Where it lives |
|---|---|---|
| Transaction time | What did the database know at commit 42? | Store commit history and snapshots. |
| Valid time | When did the fact hold in the real world? | Explicit timestamps or interval nodes on claims. |

Transaction time advances monotonically with every write commit. Suppose an engineer corrects a backdated service transfer on Tuesday for an ownership change that took effect the previous Monday. Transaction time records Tuesday (when the database learned of the change); valid time records Monday (when the new team took ownership).

Modeling valid time explicitly attaches half-open intervals (`[start, end)`) with explicit UTC offsets to each claim node, distinguishing unknown endpoints from unbounded ones. Querying a historical commit answers audit questions ("what did the deployment gate see on Monday?"), while filtering valid-time intervals answers domain questions ("who owned billing on Monday, given everything known today?").

## Next steps

Sparkles manages transaction-time commits, snapshots, and branches natively in [Versions and branches](../features/versions-and-branches.md), and builds PROV-O claim graphs and valid-time projections in [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md).

Continue to [Chapter 3: Querying and updating with SPARQL](sparql.md) to match patterns, traverse paths, inspect annotations, and apply atomic updates over the operations graph.

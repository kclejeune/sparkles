---
description: Learn how to attach sources, citations, revision history, and validity windows to individual RDF statements using RDF 1.2 triple terms, reifiers, annotation syntax, PROV-O lineage, and bitemporal timelines.
---

# RDF 1.2, provenance, and time

A plain RDF triple records a single subject-predicate-object fact and has no fourth slot for its literature citation, confidence score, revision history, or validity window. Knowledge graphs built from curated databases, scientific literature, or regulatory feeds need to qualify individual statements, retain superseded claims without asserting them as current truth, and distinguish when a fact held in the world from when it entered the store.

**RDF 1.2** solves statement-level annotation inside the triple model itself by turning statements into immutable values (**triple terms**) that named or anonymous **reifiers** can cite, link with standard **provenance** vocabularies (tracking origin, authorship, and revision lineage), and bound on separate valid-time and transaction-time axes. Applied to `bio-kb.trig` from [Graphs, IRIs, and triples](rdf-graphs.md), those mechanisms attach literature citations and confidence scores to `bio:imatinib` assertions and track regulatory approval transitions without altering live queries.

## Per-edge metadata limits

A triple `(subject, predicate, object)` provides three positions and omits edge attributes. Plain-RDF workarounds fail once multiple statements share a subject:

- **Subject-attached metadata:** adding `prov:wasDerivedFrom` and `bio:curatedOn` directly to imatinib breaks once the drug treats two separate indications (chronic myeloid leukemia and gastrointestinal stromal tumor) backed by different clinical trials and curation dates. Nothing binds a citation or date to one specific `bio:treats` edge.
- **One named graph per triple:** isolating each edge in a singleton named graph works syntactically, yet named graphs already partition ingestion feeds, access boundaries, and bulk replacements. Minting millions of single-triple graphs fragments graph management and conflates feed provenance with per-claim audit metadata.

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

bio:imatinib bio:treats bio:cml , bio:gist ;
    prov:wasDerivedFrom pub:pmid-11287972 , pub:pmid-12181401 ;
    bio:curatedOn "2024-03-15"^^xsd:date , "2024-06-20"^^xsd:date .
```

Every outgoing edge shares the same subject node `bio:imatinib`, so a query cannot determine whether `pub:pmid-11287972` and 2024-03-15 back `bio:cml` or `bio:gist`. RDF requires a direct representation for **statements about statements** within the graph.

## Classic RDF reification

In RDF, **reification** means turning a triple into a resource of its own so other triples can make statements about it. RDF 1.0 **standard reification** (defined in [W3C RDF 1.2 Schema](https://www.w3.org/TR/rdf12-schema/#ch_reificationvocab)) models a statement as an intermediate `rdf:Statement` resource with three structural edges pointing to its subject, predicate, and object.

Recording that curation record `bio:curation-42` verified that `bio:imatinib` treats `bio:cml` from a PubMed trial report (via `prov:wasDerivedFrom` from W3C PROV-O, the Provenance Ontology introduced below) takes seven triples:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

bio:imatinib bio:treats bio:cml .

bio:curation-42 a rdf:Statement ;
    rdf:subject bio:imatinib ;
    rdf:predicate bio:treats ;
    rdf:object bio:cml ;
    prov:wasDerivedFrom pub:pmid-11287972 ;
    bio:curatedOn "2024-03-15"^^xsd:date .
```

Classic reification imposes three structural and query penalties:

- **Four-triple overhead:** reifying one statement adds four structural triples (`rdf:type`, `rdf:subject`, `rdf:predicate`, `rdf:object`) before storing any provenance attribute.
- **No structural integrity:** RDF does not guarantee that an `rdf:Statement` node has exactly one subject, predicate, and object. A malformed graph can omit a component or attach conflicting `rdf:object` edges.
- **Four-way query joins:** reading metadata for an edge requires joining the statement node's type and three component edges beside the base triple.

## RDF 1.2 triple terms and reifiers

[W3C RDF 1.2 Concepts](https://www.w3.org/TR/rdf12-concepts/) replaces classic reification's four-triple pattern with **triple terms** and **reifiers**, while retaining legacy `rdf:Statement` for compatibility.

### Triple terms

A **triple term**, written `<<( s p o )>>`, promotes a triple into an atomic RDF term valid in **object position**. As an immutable value, every triple term is structurally complete with one subject, one predicate, and one object, and stores index it under one term ID.

### Reifiers and `rdf:reifies`

A **reifier** is an IRI or blank node denoting a specific claim, curation record, extraction run, or citation. The predicate `rdf:reifies` links a reifier to a triple term, replacing classic reification's four structural edges with one:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

bio:imatinib bio:treats bio:cml .

bio:curation-42 rdf:reifies <<( bio:imatinib bio:treats bio:cml )>> ;
    prov:wasDerivedFrom pub:pmid-11287972 ;
    bio:confidence 0.98 ;
    bio:curatedOn "2024-03-15"^^xsd:date .

bio:curation-57 rdf:reifies <<( bio:imatinib bio:treats bio:cml )>> ;
    prov:wasDerivedFrom pub:pmid-12637609 ;
    bio:confidence 0.99 ;
    bio:curatedOn "2024-06-20"^^xsd:date .
```

Separating the **reifier** from the **triple term** prevents metadata conflation. When a follow-up Phase III trial curation (`bio:curation-57`) confirms the same indication from a separate paper (`pub:pmid-12637609`), each reifier links to the shared triple term via `rdf:reifies` while keeping its own citation, confidence score, and curation date isolated. Attaching attributes directly to the triple term would merge both papers, scores, and dates onto one node, erasing which study produced which confidence score.

| Mechanism | Structural triples | Integrity guarantee | Multiple independent citations |
|---|---|---|---|
| Classic `rdf:Statement` | 4 per statement | None; parts can be missing or repeated. | Separate `rdf:Statement` nodes, 4 triples each. |
| RDF 1.2 `rdf:reifies` | 1 per reifier | Atomic triple term with exact `(s, p, o)`. | Multiple reifiers linked to one triple term. |

### Asserted vs. unasserted claims

Under [W3C RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/), an `rdf:reifies` triple does **not** assert its embedded triple in the graph. The asserted edge `bio:imatinib bio:treats bio:cml .` and the reification triple `bio:curation-42 rdf:reifies <<( ... )>> .` are logically independent.

That separation lets a knowledge base store disputed, retracted, or exploratory hypotheses without polluting live queries. When a drug-repurposing hypothesis fails clinical validation, deleting the asserted triple excludes the claim from active clinical queries while preserving its curation reifier as audit history.

> **Check your intuition:** A dataset contains `bio:curation-42 rdf:reifies <<( bio:imatinib bio:treats bio:cml )>>` and its PROV-O metadata, with no standalone triple asserting the indication. Does a query for `bio:imatinib bio:treats ?disease` return `bio:cml`?

<details>
<summary>Reveal answer</summary>

No. Reifying a triple term references a statement without asserting it. Retracting the asserted edge removes it from live indication queries while keeping `bio:curation-42` intact as historical provenance.

</details>

## Turtle 1.2 annotation syntax

Asserting a triple and annotating it simultaneously makes repeating its terms inside `<<( ... )>>` redundant. [Turtle 1.2](https://www.w3.org/TR/rdf12-turtle/) adds **annotation syntax** (`{| ... |}`) directly after the object:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>

bio:imatinib bio:treats bio:cml
    {| prov:wasDerivedFrom pub:pmid-11287972 ;
       bio:confidence 0.98 |} .
```

The parser expands that block into four triples: the asserted edge, a blank-node reifier linked to the triple term via `rdf:reifies`, and the two annotation edges on that reifier.

```mermaid
flowchart TD
    drug["bio:imatinib"] -->|"bio:treats"| cml["bio:cml"]
    r["Reifier _:r"] -->|"rdf:reifies"| term["<<( bio:imatinib bio:treats bio:cml )>>"]
    r -->|"prov:wasDerivedFrom"| pmid["pub:pmid-11287972"]
    r -->|"bio:confidence"| conf["0.98 (xsd:decimal)"]
```

An anonymous blank-node reifier suffices for write-once metadata, whereas an explicit IRI reifier (placed after `~` before `{| ... |}`) allows later statements to cite, audit, or supersede that claim:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>

bio:imatinib bio:treats bio:cml ~ bio:curation-42
    {| prov:wasDerivedFrom pub:pmid-11287972 ;
       bio:confidence 0.98 |} .
```

## Source provenance with PROV-O

W3C **[PROV-O](https://www.w3.org/TR/prov-o/)** (Provenance Ontology, `http://www.w3.org/ns/prov#`) models provenance around **entities** (curated records or claims), **activities** (curation reviews, literature extraction runs), and **agents** (curators, institutions, automated extractors). Core predicates capture claim audit trails:

- **Source derivation (`prov:wasDerivedFrom`):** links a claim reifier to its supporting paper, clinical trial record, or regulatory document.
- **Attribution (`prov:wasAttributedTo`):** identifies the curator, institution, or extraction pipeline that produced the claim.
- **Generation time (`prov:generatedAtTime`):** records when the claim was created.
- **Invalidation time (`prov:invalidatedAtTime`):** records when the claim ceased to be active.
- **Revision lineage (`prov:wasRevisionOf`):** chains a replacement claim to the claim it superseded.

When confirmatory clinical trial data upgrades `bio:imatinib` from `bio:AcceleratedApproval` to `bio:FullApproval`, the graph retracts the old asserted edge, invalidates the retired claim backed by the initial label, and asserts the replacement linked via `prov:wasRevisionOf`:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pub:  <https://pubmed.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

bio:claim-1 rdf:reifies <<( bio:imatinib bio:approvalStatus bio:AcceleratedApproval )>> ;
    prov:wasDerivedFrom bio:fda-label-2001 ;
    prov:wasAttributedTo bio:curator-oncology ;
    prov:invalidatedAtTime "2003-12-08T00:00:00Z"^^xsd:dateTime .

bio:imatinib bio:approvalStatus bio:FullApproval ~ bio:claim-2
    {| prov:wasDerivedFrom pub:pmid-12637609 ;
       prov:wasAttributedTo bio:curator-oncology ;
       prov:wasRevisionOf bio:claim-1 ;
       prov:generatedAtTime "2003-12-08T00:00:00Z"^^xsd:dateTime |} .
```

Live queries for `bio:imatinib bio:approvalStatus ?status` return only `bio:FullApproval` because `bio:claim-1` is unasserted, whereas audit queries traverse `prov:wasRevisionOf` to reconstruct the complete regulatory lineage.

## Valid time and transaction time

Time-varying knowledge bases separate two independent timelines, an approach called **bitemporal modeling**. Collapsing them into one `updatedAt` timestamp breaks retroactive corrections and regulatory audits.

| Timeline | Meaning | Mutability |
|---|---|---|
| Transaction time | State recorded in the store at commit $T$. | Monotonic and append-only; never backdated. |
| Valid time | Interval when the fact held in the real world. | Editable retroactively as corrections arrive. |

Suppose a regulatory agency updates an indication's clinical approval status effective March 1 (`2026-03-01T00:00:00Z`), and the curation pipeline ingests and commits the bulletin on March 4 (`2026-03-04T14:00:00Z`).

- **Audit query (transaction time):** "Which approval status did a clinical decision query observe for `bio:imatinib` on March 2 at noon?" Answer: `bio:AcceleratedApproval`, because the March 4 commit did not exist yet.
- **Domain query (valid time):** "Given current curated knowledge, what was the effective regulatory status of `bio:imatinib` on March 2 at noon?" Answer: `bio:FullApproval`, because the backdated valid-time interval begins March 1.

Both queries inspect the same valid-time instant (`2026-03-02T12:00:00Z`) against two different transaction-time commits:

| Query perspective | Valid time queried | Transaction commit | Returned status |
|---|---|---|---|
| Regulatory audit (point-in-time store view) | `2026-03-02T12:00:00Z` | Commit 1 (before March 4) | `bio:AcceleratedApproval` |
| Current domain view (retroactive correction) | `2026-03-02T12:00:00Z` | Commit 2 (`2026-03-04T14:00:00Z`) | `bio:FullApproval` |

Valid-time modeling attaches start and end timestamps to claim reifiers as a **half-open interval** $[\text{validFrom}, \text{validUntil})$ (including its start timestamp and excluding its end timestamp) using [XML Schema Datatypes](https://www.w3.org/TR/xmlschema11-2/) `xsd:dateTime` literals with explicit Coordinated Universal Time (UTC) offsets. Half-open bounds prevent transition overlap: `2026-03-01T00:00:00Z` belongs solely to the new interval.

When a domain needs structured temporal entities or interval relations such as overlap or containment, W3C [OWL-Time](https://www.w3.org/TR/owl-time/) supplies standard classes and properties.

Keep an omitted `validUntil` (still open-ended) distinct from an explicit unknown marker so queries never treat incomplete historical records as active forever.

> **Check your intuition:** A regulatory approval takes effect on March 1, and the curation pipeline commits the bulletin on March 4. Which timeline changes for March 2 at noon once the March 4 commit lands, and which timeline still returns the prior status observed by a clinical query on March 2?

<details>
<summary>Reveal answer</summary>

Valid time updates retroactively so queries over March 2's real-world interval return the updated approval status. Transaction time remains append-only, so replaying the March 2 store commit returns the prior status observed before the March 4 ingestion.

</details>

With these additions, `bio-kb.trig` stays auditable without changing live clinical queries. Active edges answer live reads, `bio:curation-42` cites `pub:pmid-11287972` with a confidence score on the indication edge, retired approval claims remain queryable via `rdf:reifies`, and separate timelines isolate store commits from real-world effective dates.

## In Sparkles

Sparkles indexes RDF 1.2 triple terms natively in its dictionary and parses Turtle 1.2, TriG 1.2, N-Triples 1.2, and N-Quads 1.2 alongside [SPARQL 1.2](https://www.w3.org/TR/sparql12-query/) annotations. Each mutating write creates an immutable transaction-time commit (no-op writes create no commit), so queries replay retained history by revision or branch while PROV-O reifiers and valid-time intervals live in the graph.

See [Versions and branches](../features/versions-and-branches.md) for transaction-time snapshots, diffs, and branch isolation, and [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md) for PROV-O claim pipelines and valid-time projections.

Continue to [Querying and updating with SPARQL](sparql.md) to match graph patterns, traverse variable-depth paths, query RDF 1.2 annotations, and apply atomic updates.

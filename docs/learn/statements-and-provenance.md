---
description: Learn how to attach sources, citations, revision history, and validity windows to individual RDF statements using RDF 1.2 triple terms, reifiers, annotation syntax, PROV-O lineage, and bitemporal timelines.
---

# RDF 1.2, provenance, and time

A plain RDF triple records a single subject-predicate-object fact and has no fourth slot for its advisory source, confidence score, revision history, or validity window. Knowledge graphs built from Software Bill of Materials (SBOM) inventories, vulnerability feeds, or compliance pipelines need to qualify individual statements, retain superseded claims without asserting them as current truth, and distinguish when a fact held in the world from when it entered the store.

**RDF 1.2** solves statement-level annotation inside the triple model itself by turning statements into immutable values (**triple terms**) that named or anonymous **reifiers** can cite, link with standard **provenance** vocabularies (tracking origin, authorship, and revision lineage), and bound on separate valid-time and transaction-time axes.

In the shared Software Bill of Materials (SBOM) dataset (`sbom-kb.trig` from [Graphs, IRIs, and triples](rdf-graphs.md)), shipped services (Gateway API, Billing Worker, and Auth Proxy) depend on the shared library ASN.1 Parser (`sbom:asn1-parser`), which is linked to a synthetic vulnerability report (`sbom:adv-example-1`). RDF 1.2 attaches Open Source Vulnerabilities (OSV) and National Vulnerability Database (NVD) bulletin citations, confidence scores, and advisory triage transitions directly to those vulnerability links without altering live queries.

## Per-edge metadata limits

A triple `(subject, predicate, object)` provides three positions and omits edge attributes. Plain-RDF workarounds fail once multiple statements share a subject (the advisory identifiers EX-ADV-0001 and EX-ADV-0002, OSV and NVD feed URLs under `https://example.org/osv#`, dates, and Common Vulnerability Scoring System (CVSS) or confidence scores in these examples are synthetic teaching data):

- Attaching `prov:wasDerivedFrom` and `sbom:triagedOn` directly to ASN.1 Parser breaks once the library is affected by two separate advisories (EX-ADV-0001 and EX-ADV-0002) backed by different upstream bulletins and triage dates, because nothing binds a source or date to one specific `sbom:affectedBy` edge.
- Isolating each edge in a singleton named graph works syntactically, yet named graphs already partition ingestion feeds, access boundaries, and bulk replacements. Minting millions of single-triple graphs fragments graph management and conflates feed provenance with per-claim audit metadata.

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 , sbom:adv-example-2 ;
    prov:wasDerivedFrom osv:OSV-EX-0001 , osv:OSV-EX-0002 ;
    sbom:triagedOn "2026-02-18"^^xsd:date , "2026-03-04"^^xsd:date .
```

Every outgoing edge shares the same subject node `sbom:asn1-parser`, so a query cannot determine whether `osv:OSV-EX-0001` and 2026-02-18 back `sbom:adv-example-1` or `sbom:adv-example-2`. RDF requires a direct representation for **statements about statements** within the graph.

## Classic RDF reification

In RDF, **reification** means turning a triple into a resource of its own so other triples can make statements about it. RDF 1.0 **standard reification** (defined in [W3C RDF 1.2 Schema](https://www.w3.org/TR/rdf12-schema/#ch_reificationvocab)) models a statement as an intermediate `rdf:Statement` resource with three structural edges pointing to its subject, predicate, and object.

Recording that triage claim `sbom:claim-42` verified that `sbom:asn1-parser` is affected by `sbom:adv-example-1` from an OSV bulletin (via `prov:wasDerivedFrom` from W3C PROV-O, the Provenance Ontology introduced below) takes seven triples:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 .

sbom:claim-42 a rdf:Statement ;
    rdf:subject sbom:asn1-parser ;
    rdf:predicate sbom:affectedBy ;
    rdf:object sbom:adv-example-1 ;
    prov:wasDerivedFrom osv:OSV-EX-0001 ;
    sbom:triagedOn "2026-02-18"^^xsd:date .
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

A **reifier** is an IRI or blank node denoting a specific claim, triage record, scanner run, or advisory citation. The predicate `rdf:reifies` links a reifier to a triple term, replacing classic reification's four structural edges with one:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 .

sbom:claim-42 rdf:reifies <<( sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 )>> ;
    prov:wasDerivedFrom osv:OSV-EX-0001 ;
    sbom:confidence 0.96 ;
    sbom:triagedOn "2026-02-18"^^xsd:date .

sbom:claim-57 rdf:reifies <<( sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 )>> ;
    prov:wasDerivedFrom osv:NVD-EX-0001 ;
    sbom:confidence 0.99 ;
    sbom:triagedOn "2026-02-20"^^xsd:date .
```

Separating the **reifier** from the **triple term** prevents metadata conflation. When a follow-up NVD verification (`sbom:claim-57`) confirms the same vulnerability from a separate bulletin (`osv:NVD-EX-0001`), each reifier links to the shared triple term via `rdf:reifies` while keeping its own citation, confidence score, and triage date isolated. Attaching attributes directly to the triple term would merge both bulletins, scores, and dates onto one node, erasing which feed produced which confidence score.

| Mechanism | Structural triples | Integrity guarantee | Multiple independent citations |
|---|---|---|---|
| Classic `rdf:Statement` | 4 per statement | None; parts can be missing or repeated. | Separate `rdf:Statement` nodes, 4 triples each. |
| RDF 1.2 `rdf:reifies` | 1 per reifier | Atomic triple term with exact `(s, p, o)`. | Multiple reifiers linked to one triple term. |

### Asserted vs. unasserted claims

Under [W3C RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/), an `rdf:reifies` triple does **not** assert its embedded triple in the graph. The asserted edge `sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 .` and the reification triple `sbom:claim-42 rdf:reifies <<( ... )>> .` are logically independent.

That separation lets a knowledge base store disputed, retracted, or scanner-flagged hypotheses without polluting live queries. When a vulnerability finding turns out to be a false positive or is superseded by a revocation notice, deleting the asserted triple excludes the claim from active release gates while preserving its triage reifier as audit history.

> **Check your intuition.** A dataset contains `sbom:claim-42 rdf:reifies <<( sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 )>>` and its PROV-O metadata, with no standalone triple asserting the vulnerability edge. Does a query for `sbom:asn1-parser sbom:affectedBy ?advisory` return `sbom:adv-example-1`?

<details>
<summary>Reveal answer</summary>

No. Reifying a triple term references a statement without asserting it. Retracting the asserted edge removes it from live vulnerability queries while keeping `sbom:claim-42` intact as historical provenance.

</details>

## Turtle 1.2 annotation syntax

Asserting a triple and annotating it simultaneously makes repeating its terms inside `<<( ... )>>` redundant. [Turtle 1.2](https://www.w3.org/TR/rdf12-turtle/) adds **annotation syntax** (`{| ... |}`) directly after the object:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>

sbom:asn1-parser sbom:affectedBy sbom:adv-example-1
    {| prov:wasDerivedFrom osv:OSV-EX-0001 ;
       sbom:confidence 0.96 |} .
```

The parser expands that block into four triples: the asserted edge, a blank-node reifier linked to the triple term via `rdf:reifies`, and the two annotation edges on that reifier.

```mermaid
flowchart TD
    comp["sbom:asn1-parser"] -->|"sbom:affectedBy"| adv["sbom:adv-example-1"]
    r["Reifier _:r"] -->|"rdf:reifies"| term["<<( sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 )>>"]
    r -->|"prov:wasDerivedFrom"| osv["osv:OSV-EX-0001"]
    r -->|"sbom:confidence"| conf["0.96 (xsd:decimal)"]
```

An anonymous blank-node reifier suffices for write-once metadata, whereas an explicit IRI reifier (placed after `~` before `{| ... |}`) allows later statements to cite, audit, or supersede that claim:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>

sbom:asn1-parser sbom:affectedBy sbom:adv-example-1 ~ sbom:claim-42
    {| prov:wasDerivedFrom osv:OSV-EX-0001 ;
       sbom:confidence 0.96 |} .
```

## Source provenance with PROV-O

W3C **[PROV-O](https://www.w3.org/TR/prov-o/)** (Provenance Ontology, `http://www.w3.org/ns/prov#`) models provenance around **entities** (advisory claims or SBOM records), **activities** (triage reviews, feed ingestion runs), and **agents** (security analysts, teams, automated scanners). Core predicates capture claim audit trails:

- **Source derivation (`prov:wasDerivedFrom`):** links a claim reifier to its supporting OSV bulletin, NVD record, or vendor security notice.
- **Attribution (`prov:wasAttributedTo`):** identifies the analyst, security team, or automated scanner that produced the claim.
- **Generation time (`prov:generatedAtTime`):** records when the claim was created.
- **Invalidation time (`prov:invalidatedAtTime`):** records when the claim ceased to be active.
- **Revision lineage (`prov:wasRevisionOf`):** chains a replacement claim to the claim it superseded.

When confirmatory NVD analysis upgrades `sbom:asn1-parser` from `sbom:UnderReview` to `sbom:ConfirmedVulnerable`, the graph retracts the old asserted edge, invalidates the retired claim backed by the initial OSV entry, and asserts the replacement linked via `prov:wasRevisionOf`:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX osv:  <https://example.org/osv#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:claim-1 rdf:reifies <<( sbom:asn1-parser sbom:advisoryStatus sbom:UnderReview )>> ;
    prov:wasDerivedFrom osv:OSV-EX-0001 ;
    prov:wasAttributedTo sbom:triage-bot ;
    sbom:effectiveFrom "2026-02-18T00:00:00Z"^^xsd:dateTime ;
    sbom:effectiveUntil "2026-03-01T00:00:00Z"^^xsd:dateTime ;
    prov:invalidatedAtTime "2026-03-04T14:00:00Z"^^xsd:dateTime .

sbom:asn1-parser sbom:advisoryStatus sbom:ConfirmedVulnerable ~ sbom:claim-2
    {| prov:wasDerivedFrom osv:NVD-EX-0001 ;
       prov:wasAttributedTo sbom:secops-team ;
       prov:wasRevisionOf sbom:claim-1 ;
       sbom:effectiveFrom "2026-03-01T00:00:00Z"^^xsd:dateTime ;
       prov:generatedAtTime "2026-03-04T14:00:00Z"^^xsd:dateTime |} .
```

Live queries for `sbom:asn1-parser sbom:advisoryStatus ?status` return only `sbom:ConfirmedVulnerable` because `sbom:claim-1` is unasserted, whereas audit queries traverse `prov:wasRevisionOf` to reconstruct the complete advisory lineage.

## Valid time and transaction time

Time-varying knowledge bases separate two independent timelines, an approach called **bitemporal modeling**. Collapsing them into one `updatedAt` timestamp breaks retroactive corrections and compliance audits.

| Timeline | Meaning | Mutability |
|---|---|---|
| Transaction time | State recorded in the store at commit $T$. | Monotonic and append-only; never backdated. |
| Valid time | Interval when the fact held in the real world. | Editable retroactively as corrections arrive. |

Suppose an upstream NVD bulletin upgrades the advisory status of `sbom:asn1-parser` effective March 1 (`2026-03-01T00:00:00Z`), and the advisory ingestion pipeline commits the update on March 4 (`2026-03-04T14:00:00Z`).

- A transaction-time audit query asking which advisory status a release gate observed for `sbom:asn1-parser` on March 2 at noon returns `sbom:UnderReview`, because the March 4 commit did not exist yet.
- A valid-time domain query asking what the effective advisory status of `sbom:asn1-parser` was on March 2 at noon under current security intelligence returns `sbom:ConfirmedVulnerable`, because the backdated valid-time interval begins March 1.

Both queries inspect the same valid-time instant (`2026-03-02T12:00:00Z`) against two different transaction-time commits:

| Query perspective | Valid time queried | Transaction commit | Returned status |
|---|---|---|---|
| Compliance audit (point-in-time store view) | `2026-03-02T12:00:00Z` | Commit 1 (before March 4) | `sbom:UnderReview` |
| Current domain view (retroactive correction) | `2026-03-02T12:00:00Z` | Commit 2 (`2026-03-04T14:00:00Z`) | `sbom:ConfirmedVulnerable` |

Valid-time modeling attaches `sbom:effectiveFrom` and `sbom:effectiveUntil` timestamps to claim reifiers as a **half-open interval** $[\text{effectiveFrom}, \text{effectiveUntil})$ (including its start timestamp and excluding its end timestamp) using [XML Schema Datatypes](https://www.w3.org/TR/xmlschema11-2/) `xsd:dateTime` literals with explicit Coordinated Universal Time (UTC) offsets. Half-open bounds prevent transition overlap: `2026-03-01T00:00:00Z` belongs solely to the new interval.

When a domain needs structured temporal entities or interval relations such as overlap or containment, W3C [OWL-Time](https://www.w3.org/TR/owl-time/) supplies standard classes and properties.

Keep an omitted `sbom:effectiveUntil` (still open-ended) distinct from an explicit unknown marker so queries never treat incomplete historical records as active forever.

> **Check your intuition:** An upstream advisory takes effect on March 1, and the ingestion pipeline commits the bulletin on March 4. Which timeline changes for March 2 at noon once the March 4 commit lands, and which timeline still returns the prior status observed by a release gate on March 2?

<details>
<summary>Reveal answer</summary>

Valid time updates retroactively so queries over March 2's real-world interval return the confirmed vulnerability status. Transaction time remains append-only, so replaying the March 2 store commit returns the prior status observed before the March 4 ingestion.

</details>

With these additions, `sbom-kb.trig` stays auditable without changing live vulnerability queries. Active edges answer live reads, `sbom:claim-42` cites `osv:OSV-EX-0001` with a confidence score on the advisory edge, retired triage claims remain queryable via `rdf:reifies`, and separate timelines isolate store commits from real-world effective dates.

## In Sparkles

Sparkles indexes RDF 1.2 triple terms natively in its dictionary and parses Turtle 1.2, TriG 1.2, N-Triples 1.2, and N-Quads 1.2 alongside [SPARQL 1.2](https://www.w3.org/TR/sparql12-query/) annotations. Each mutating write creates an immutable transaction-time commit (no-op writes create no commit), so queries replay retained history by revision or branch while PROV-O reifiers and valid-time intervals live in the graph.

See [Versions and branches](../features/versions-and-branches.md) for transaction-time snapshots, diffs, and branch isolation, and [Agent memory, GraphRAG, and ingestion](../features/agent-memory-and-graphrag.md) for PROV-O claim pipelines and valid-time projections.

Continue to [Querying and updating with SPARQL](sparql.md) to match graph patterns, traverse variable-depth paths, query RDF 1.2 annotations, and apply atomic updates.

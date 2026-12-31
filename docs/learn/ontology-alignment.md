---
description: Learn how to connect independent vocabularies without breaking reasoning, covering category collisions, upper ontologies like BFO, soft mappings with SKOS and SSSOM, modular imports, clash debugging, and vocabulary governance.
---

# Ontology alignment

Domain ontologies authored independently rarely share class hierarchies or modeling commitments, even when they describe overlapping concepts with identical labels. Merging two RDF graphs succeeds syntactically, yet logical reasoning breaks as soon as a bridge axiom equates classes from incompatible ontological categories, such as a coordinated vulnerability disclosure process and an advisory document that happen to share the label `"Vulnerability disclosure"`.

**Ontology alignment** connects overlapping vocabularies without breaking entailments or introducing unsatisfiable classes. Safe alignment grounds domain classes beneath a shared upper ontology, selects the weakest sufficient mapping relation, imports logically preserving locality modules instead of full upstream files, isolates clashes with minimal justifications, and governs persistent identifiers across versions.

The worked examples below extend the running Software Bill of Materials (SBOM) example (`sbom-kb.trig`, which links shipped services such as Gateway API, Billing Worker, and Auth Proxy to shared libraries like TLS Core and vulnerable library ASN.1 Parser) by aligning four teaching vocabularies modeled after Software Package Data Exchange ([SPDX 3.0.1](https://spdx.dev/)), [CycloneDX](https://cyclonedx.org/) Vulnerability Exploitability eXchange (VEX), and Open Source Vulnerabilities ([OSV](https://osv.dev/)) / National Vulnerability Database ([NVD](https://nvd.nist.gov/)) concepts. Classes such as `cdx:Disclosure`, `spdx:VulnerablePackage`, and `osv:CriticalComponent` are illustrative local teaching extensions under `example.org` and are not official normative classes in SPDX 3.0.1, CycloneDX VEX, or OSV:

- **Supply-chain ontology (`sbom:`, `https://example.org/sbom#`):** carried forward from the earlier guides, where `sbom:ReleaseArtifact` denotes a shipped software service and `sbom:Disclosure` denotes a coordinated vulnerability disclosure process unfolding over time.
- **Illustrative CycloneDX VEX vocabulary (`cdx:`, `https://example.org/cyclonedx#`):** defines local teaching classes for structured VEX advisory documents (`cdx:Disclosure`, an illustrative extension outside the normative CycloneDX VEX schema) and compliance auditor roles.
- **Illustrative SPDX 3.0.1 vocabulary (`spdx:`, `https://example.org/spdx#`):** defines local teaching classes for software packages (`spdx:SoftwarePackage`), build metadata, and regulated vulnerability tiers (`spdx:VulnerablePackage`, an illustrative extension outside normative SPDX 3.0.1).
- **Illustrative NVD / OSV advisory vocabulary (`osv:`, `https://example.org/osv#`):** defines local teaching classes for external vulnerability records, affected component severities (`osv:CriticalComponent`, an illustrative extension outside the normative OSV schema), and maintainer records.

## Ontology collisions

Combining independent ontologies fails when matching labels hide incompatible categories, or when equivalence axioms export unintended logical commitments across vocabularies.

### Label mismatches and category clashes

Lexical matching aligns terms by string similarity on `rdfs:label` or local names, which fails on homonyms and synonyms:

- **Homonyms (same label, different category):** both `sbom:Disclosure` and `cdx:Disclosure` carry the label "Vulnerability disclosure", yet one denotes a coordinated disclosure process unfolding over time while the other denotes a structured vendor advisory document filed in a VEX feed. Similarly, `sbom:Build` can denote a CI build execution process while `spdx:Build` in a catalog can denote a static build-manifest record.
- **Synonyms (different identifiers, same domain concept):** one knowledge base names a risk tier `sbom:CriticalVulnComponent` while an NVD/OSV vocabulary names the same set of components `osv:CriticalComponent`, hiding an overlap that lexical matching misses when labels diverge.

Deeper collisions stem from **ontological category mismatches**, where two organizations model the same real-world phenomenon as different kinds of entities (illustrated below with corporate directory `org:` alongside `sbom:`, `cdx:`, and `spdx:`):

- **Object versus role:** a corporate directory models `org:Maintainer` as a permanent class of employees, whereas a supply-chain governance ontology models `sbom:MaintainerRole` as a temporary role a developer holds only while owning a package.
- **Process versus information record:** the supply-chain ontology models `sbom:Disclosure` as an operational process with an embargo window and disclosure timeline, whereas a CycloneDX VEX feed models `cdx:Disclosure` as a mutable document with an author and revision count.
- **Type versus instance:** a package taxonomy models `spdx:TlsCore` as a class of all builds and installations of TLS Core, whereas a release catalog models `sbom:tls-core` as a single named individual representing one versioned library entry.

### Equivalence and property clashes

Faced with matching labels, a hasty integration links the two vocabularies directly using `owl:equivalentClass` (for classes) or `owl:sameAs` (for individuals). Both axioms are bidirectional equivalence relations: class equivalence asserts mutual subclassing ($A \sqsubseteq B$ and $B \sqsubseteq A$), while individual equality merges every asserted and inferred property of two individuals in both directions.

Suppose `sbom:` declares disclosures as operational processes disjoint from documents, `cdx:` declares VEX disclosures as documents, and a naive alignment bridge equates the two `"Vulnerability disclosure"` classes:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX cdx:  <https://example.org/cyclonedx#>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Supply-chain ontology: disclosures are operational processes, disjoint from documents
sbom:Disclosure rdfs:subClassOf sbom:OperationalProcess .
sbom:OperationalProcess owl:disjointWith sbom:Document .

# CycloneDX VEX feed: disclosures are structured advisory documents
cdx:Disclosure rdfs:subClassOf sbom:Document .

# Naive alignment bridge equating matching labels
sbom:Disclosure owl:equivalentClass cdx:Disclosure .
```

The bidirectional equivalence forces every `sbom:Disclosure` to be a `cdx:Disclosure`, hence a `sbom:Document`, while also remaining a `sbom:OperationalProcess`. Because processes and documents are mutually disjoint, no individual can satisfy both constraints simultaneously.

An OWL 2 classifier immediately marks both disclosure classes **unsatisfiable** (equivalent to `owl:Nothing`, written $\bot$). If the ABox (the set of asserted instance facts) contains even one asserted event such as `sbom:disc-4102 a sbom:Disclosure`, the entire merged knowledge base becomes **inconsistent** and entails every statement by logical explosion.

Even without explicit disjointness, careless `owl:sameAs` links trigger cascading merges across datasets. Equating a coordinated disclosure process with its published VEX document merges embargo durations with JSON schema versions, and transitivity spreads that conflation to every third dataset linked to either IRI.

Property reuse can trigger collisions without any equivalence axiom at all. In RDFS and OWL, multiple domain or range declarations on the same property intersect instead of taking a union, inferring membership in every declared class.

Suppose both vocabularies reuse one review property (`sbom:reviewedBy`): the supply-chain ontology declares it from operational processes to incident response teams, CycloneDX declares it from documents to compliance auditors, and an assertion links disclosure `sbom:disc-4102` to `sbom:secops-team`:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX cdx:  <https://example.org/cyclonedx#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

sbom:reviewedBy rdfs:domain sbom:OperationalProcess ;
                rdfs:range sbom:IncidentResponseTeam .
sbom:reviewedBy rdfs:domain sbom:Document ;
                rdfs:range cdx:ComplianceAuditor .

sbom:disc-4102 sbom:reviewedBy sbom:secops-team .
```

Asserting that single triple infers `sbom:disc-4102` as both an operational process and a document, while inferring `sbom:secops-team` as both an incident response team and a compliance auditor. RDFS alone derives those intersecting types silently; once paired with the earlier OWL disjointness axiom between `sbom:OperationalProcess` and `sbom:Document`, an OWL classifier marks the merged graph inconsistent immediately.

## Upper ontologies and BFO

Preventing category clashes across dozens of domain vocabularies requires agreeing on high-level categories before domain modeling begins. An **upper ontology** (also called a top-level or foundational ontology) defines domain-independent building blocks such as physical objects, qualities, roles, information records, and processes, together with explicit disjointness axioms separating them.

### Continuants and occurrents in BFO

**[Basic Formal Ontology (BFO)](https://basic-formal-ontology.org/)**, standardized as **[ISO/IEC 21838-2](https://www.iso.org/standard/74572.html)**, is the most widely adopted upper ontology in scientific, biomedical, and industrial engineering knowledge graphs.

BFO publishes opaque persistent IRIs under `http://purl.obolibrary.org/obo/` (for example, `BFO_0000002` for continuant and `BFO_0000003` for occurrent); readable names such as `bfo:Continuant` appear below for clarity.

Every entity under `bfo:Entity` (`BFO_0000001`) falls into exactly one of two mutually disjoint top-level branches:

- **Continuant (`BFO_0000002`):** an entity that persists through time while maintaining its identity and is wholly present at any instant it exists. A physical build server, a hardware security module, a maintainer role, and a CycloneDX advisory document have no temporal parts.
- **Occurrent (`BFO_0000003`):** an entity that unfolds in time, marks the instantaneous start or end of an unfolding entity, or is a temporal or spatiotemporal region.

  Extended processes such as a vulnerability disclosure, a CI build execution, and a security audit have temporal parts (the triage phase of a disclosure is a temporal part of that disclosure), whereas instantaneous process boundaries and zero-dimensional temporal instants occur at a single point in time without proper temporal parts.

BFO subdivides continuants and occurrents into disjoint branches separating bearers, attributes, copyable information artifacts, and unfolding events:

| BFO branch | BFO IRI | Category | Supply-chain alignment |
|---|---|---|---|
| Independent continuant | `BFO_0000004` | Bearer existing on its own, including material entity (`BFO_0000040`). | Build runner host, hardware security module, deployed server. |
| Specifically dependent continuant | `BFO_0000020` | Inheres in one or more specific independent continuants. Relational qualities have multiple bearers. | Quality (`BFO_0000019`), role (`BFO_0000023`), disposition (`BFO_0000016`). |
| Generically dependent continuant | `BFO_0000031` | Copyable information artifact. | Advisory document (`cdx:Disclosure`), SBOM manifest, software package artifact. |
| Process | `BFO_0000015` | Extended occurrent unfolding in time. | Disclosure event (`sbom:Disclosure`), CI build run. |
| Process boundary | `BFO_0000035` | Instantaneous boundary of a process, distinct from the temporal instant (`BFO_0000203`) it occupies. | Advisory publication boundary, build completion boundary. |
| Temporal region | `BFO_0000008` | Instants, intervals, and disconnected collections of them, such as a temporal instant (`BFO_0000203`) or temporal interval (`BFO_0000202`). | Publication timestamp instant, patch SLA window. |
| Spatiotemporal region | `BFO_0000011` | Part of spacetime, including extents occupied by a process or an instantaneous process boundary. | Spacetime extent of a build run on a host. |

Because `bfo:Continuant` (`BFO_0000002`) and `bfo:Occurrent` (`BFO_0000003`) are disjoint, any domain ontology that aligns its core classes beneath BFO inherits a built-in type checker across organizations that have never coordinated directly.

### Disjointness checks across teams

When both the supply-chain ontology and the CycloneDX VEX vocabulary align their classes to BFO independently, neither organization needs to know the other's classes in advance:

```turtle
PREFIX bfo:  <http://purl.obolibrary.org/obo/>
PREFIX sbom: <https://example.org/sbom#>
PREFIX cdx:  <https://example.org/cyclonedx#>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# BFO 2020 top-level disjointness and hierarchy (simplified excerpt)
# Continuant disjoint from Occurrent
bfo:BFO_0000002 owl:disjointWith bfo:BFO_0000003 .
# GenericallyDependentContinuant and Process branches
bfo:BFO_0000031 rdfs:subClassOf bfo:BFO_0000002 .
bfo:BFO_0000015 rdfs:subClassOf bfo:BFO_0000003 .

# Independent domain alignments (disclosure process vs. advisory document artifact)
sbom:Disclosure rdfs:subClassOf bfo:BFO_0000015 .
cdx:Disclosure  rdfs:subClassOf bfo:BFO_0000031 .
```

Now suppose an integration script mistakenly asserts `sbom:Disclosure owl:equivalentClass cdx:Disclosure`. The OWL 2 classifier detects the disjointness clash automatically at the TBox (schema of classes and properties) level before any instance data enters production, flagging both classes unsatisfiable.

Instead of equating the two classes, the vocabularies relate them through an explicit domain predicate such as `cdx:documentsDisclosure` (linking a VEX advisory document artifact to the vulnerability disclosure process it records).

> **Check your intuition:** An engineering ontology aligns to BFO and needs to represent package maintainers. Should `sbom:MaintainerRole` inherit from `bfo:Role` (a specifically dependent continuant borne by a person while owning a package) or should `sbom:Maintainer` be declared equivalent to `org:Engineer`?

<details>
<summary>Reveal answer</summary>

Model `sbom:MaintainerRole` under `bfo:Role`, or define a maintainer as an `org:Engineer` bearing that role. Declaring `owl:equivalentClass` between maintainer and engineer guarantees identical class extensions in every model, entailing that every engineer is a maintainer and every maintainer is an engineer. That axiom alone does not formally express temporal permanence or equate the maintainer role with an independent continuant, yet it causes downstream modeling failures by classifying non-maintainers as maintainers and applying package-ownership constraints to every engineer.

</details>

### DOLCE, PROV-O, SKOS, and Schema.org

BFO represents a realist, scientific upper ontology designed for strict OWL classification. Other widely deployed standard vocabularies make different ontological commitments to fit different workloads:

- **[DOLCE](https://www.loa.istc.cnr.it/dolce/overview.html) (Descriptive Ontology for Linguistic and Cognitive Engineering):** organizes categories around human cognition and language, distinguishing **endurants** (continuants), **perdurants** (occurrents), qualities, and social constructs such as legal organizations and contracts. Teams modeling cultural heritage, legal norms, or social artifacts often prefer DOLCE when social context matters as much as physical reality.
- **[PROV-O](https://www.w3.org/TR/prov-o/) (W3C Provenance Ontology):** provides a compact three-class provenance spine (`prov:Entity`, `prov:Activity`, `prov:Agent`) introduced in [RDF 1.2, provenance, and time](statements-and-provenance.md). PROV-O uses OWL 2 RL as its design baseline (with [W3C PROV-O Appendix A](https://www.w3.org/TR/prov-o/#owl-profile) identifying five union-domain and union-range axioms outside strict OWL 2 RL), letting teams track lineage, derivation, and revision history without committing to a full philosophical upper ontology.
- **[SKOS](https://www.w3.org/TR/skos-reference/) (Simple Knowledge Organization System):** organizes controlled vocabularies as concept schemes (`skos:ConceptScheme`) containing concepts (`skos:Concept`) linked by `skos:broader` and `skos:narrower` for search facets and thesauri, avoiding strict set-theoretic subclass entailments as covered in [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md).
- **[Schema.org](https://schema.org/):** serves web publishing and heterogeneous search markup by replacing `rdfs:domain` and `rdfs:range` with advisory `schema:domainIncludes` and `schema:rangeIncludes` annotations. Those annotations carry no formal RDFS or OWL entailment, preventing unintended type inference when thousands of publishers reuse properties loosely across domains.

| Standard | Focus | Entailment | Target domain |
|---|---|---|---|
| BFO (ISO/IEC 21838-2) | Realist upper ontology (continuant vs. occurrent). | Strict OWL disjointness across top branches. | Biomedical, scientific, and industrial engineering. |
| DOLCE | Cognitive and linguistic foundational ontology. | Formal axiomatic categories for social constructs. | Cultural heritage, legal, and socio-technical models. |
| PROV-O | Lightweight W3C provenance upper model. | OWL 2 RL design baseline (five union domain/range axioms outside RL). | Audit trails, curation pipelines, and scientific claims. |
| SKOS | Editorial concept schemes and thesauri. | Non-subsumptive hierarchy and cross-scheme links. | Taxonomies, search facets, and synonym control. |
| Schema.org | Permissive web markup vocabulary. | Advisory `domainIncludes`; no RDFS type entailment. | Public web metadata and loose cross-site search. |

## Mapping mechanisms

Alignment mechanisms range from non-entailing metadata records to strict logical equivalence. Choosing the weakest relation that satisfies downstream queries limits the blast radius of cross-ontology links.

```mermaid
flowchart TD
    q1{"Same upper-ontology<br/>category?"} -->|"No"| r1["Domain predicate or<br/>skos:relatedMatch"]
    q1 -->|"Yes"| q2{"Vetted for<br/>logical reasoning?"}
    q2 -->|"No"| r2["SSSOM record +<br/>skos:closeMatch"]
    q2 -->|"Yes"| q3{"Exact identity or<br/>co-extensive classes?"}
    q3 -->|"Yes (classes)"| r4["owl:equivalentClass<br/>+ strict gate"]
    q3 -->|"Yes (individuals)"| r5["owl:sameAs<br/>+ strict gate"]
    q3 -->|"No"| q4{"One class subsumes<br/>the other?"}
    q4 -->|"Yes"| r3["One-way rdfs:subClassOf<br/>bridge + classify"]
    q4 -->|"No (overlap only)"| r6["SSSOM + skos:closeMatch<br/>(no class subsumption)"]
```

### SSSOM and SKOS mappings

When teams first map two vocabularies, many correspondences are approximate, generated by lexical heuristics, or still awaiting domain review. Recording those links directly as OWL equivalence axioms pollutes reasoning immediately. Two W3C and community standards keep soft mappings safe:

- **SKOS exact and close matches:** [SKOS mapping predicates](https://www.w3.org/TR/skos-reference/#mapping) are OWL object properties under `skos:mappingRelation` that carry symmetry, transitivity, or disjointness rules without asserting OWL class equivalence or `owl:sameAs`. `skos:exactMatch` is symmetric and transitive for high-confidence interchangeability, whereas `skos:closeMatch` is symmetric and non-transitive so approximate matches do not chain.
- **SKOS hierarchical and associative matches:** `skos:broadMatch` and `skos:narrowMatch` are mutual OWL inverses for cross-scheme hierarchy, while `skos:relatedMatch` is symmetric and disjoint from transitive hierarchical relations, keeping editorial links separate from class subsumption.
- **[SSSOM](https://mapping-commons.github.io/sssom/) (Simple Standard for Sharing Ontological Mappings):** stores mappings as governed metadata records in a portable tab-separated values (TSV) format, with JSON and RDF serializations, paired with a YAML header declaring metadata and custom [CURIE](https://www.w3.org/TR/curie/) prefixes (Compact URIs written as `prefix:name` identifiers like `sbom:Disclosure`).

Every SSSOM row requires four slots: `subject_id`, `predicate_id`, `object_id`, and `mapping_justification` (using standardized terms from the [SEMAPV](https://mapping-commons.github.io/semantic-mapping-vocabulary/) Semantic Mapping Vocabulary to record how a link was created, such as manual curation or lexical matching).

Optional metadata slots such as `confidence` (from 0.0 to 1.0), `author_id`, and `mapping_date` record provenance and review strength. The SSSOM TSV excerpt below omits the YAML mapping-set header, custom CURIE prefix declarations, and optional trailing columns to show the four required slots for two candidate mappings without asserting any OWL logical axiom:

```text
subject_id	predicate_id	object_id	mapping_justification
sbom:Disclosure	skos:relatedMatch	cdx:Disclosure	semapv:ManualMappingCuration
sbom:CriticalVulnComponent	skos:closeMatch	osv:CriticalComponent	semapv:LexicalMatching
```

Because SSSOM stores mapping justification beside every link, along with confidence when supplied, downstream pipelines can use unreviewed lexical matches for search expansion while promoting only manually curated, high-confidence rows into logical bridge axioms.

### Subclass bridges

Once a correspondence is vetted for logical reasoning, a dedicated **bridge ontology** (or separate bridge named graph) imports both source ontologies without editing either upstream file and links local classes upward using one-way `rdfs:subClassOf` axioms:

```turtle
PREFIX bfo:  <http://purl.obolibrary.org/obo/>
PREFIX sbom: <https://example.org/sbom#>
PREFIX spdx: <https://example.org/spdx#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# One-way bridge axioms in a dedicated alignment graph
# (spdx:VulnerablePackage is an illustrative local teaching extension under example.org)
sbom:AffectedArtifact rdfs:subClassOf spdx:VulnerablePackage .
sbom:Disclosure rdfs:subClassOf bfo:BFO_0000015 .
```

One-way subclass bridging is directional: asserting $A \sqsubseteq B$ does not by itself entail $B \sqsubseteq A$. Every `sbom:AffectedArtifact` inherits compliance axioms from the illustrative local `spdx:VulnerablePackage` class without pushing internal release-gate constraints onto unrelated SPDX package classes.

Directional bridges still do **not** guarantee **conservativity** (introducing no new logical consequences over the original vocabulary of each source ontology).

If a source ontology states $A \sqsubseteq C$, a target ontology states $B \sqsubseteq D$, and an upper ontology declares $C \sqcap D \sqsubseteq \bot$, then adding $A \sqsubseteq B$ entails $A \sqsubseteq C \sqcap D$ and makes $A$ unsatisfiable. Subclass bridges therefore need the same classification and conservativity checks as equivalence bridges.

### Equivalence and classification gates

Full logical equivalence (`owl:equivalentClass` for classes, `owl:sameAs` for individuals) is reserved for two situations:

- **Intensional definitions inside one ontology:** defining a named class by necessary and sufficient logical conditions (such as defining a cardiac disorder as any disorder located in the heart in [Biomedical ontologies](use-cases/biomedical-ontology.md)) so a classifier places matching subclasses automatically.
- **Co-extensive cross-ontology identity:** merging two classes or individuals whose maintainers agree they share the same domain scope and extension under every intended model.

Before landing any logical bridge (`rdfs:subClassOf`, `owl:equivalentClass`, or `owl:sameAs`), classify the union of both source ontologies and the bridge. Verify that no class becomes unsatisfiable ($\bot$) and no new subsumptions appear among existing named classes in either source ontology.

That named-class check is fast and actionable, though narrower than full logical conservativity (which forbids any new entailment over a source signature, including complex class expressions or property axioms).

| Mechanism | Entailment | Failure mode | Storage location |
|---|---|---|---|
| SSSOM record | None until promoted. | Stale unreviewed mappings. | Mapping TSV or review metadata graph. |
| SKOS mapping (`closeMatch`, `broadMatch`) | OWL object properties (symmetry, inverse, disjointness); no class equivalence. | Mistaking `exactMatch` for `owl:sameAs` or class equivalence. | Cross-scheme thesaurus or browse layer. |
| One-way `rdfs:subClassOf` bridge | Directional inheritance ($A \sqsubseteq B$). | Non-conservative clashes or overly broad parents. | Dedicated bridge graph or bridge ontology. |
| `owl:equivalentClass` / `owl:sameAs` | Bidirectional identity ($A \equiv B$). | Cascading disjointness clashes or conflation. | Vetted release ontology after classification. |

## Modular imports and debugging

Large external ontologies complicate imports and debugging: pulling an entire upstream file adds unneeded axioms, and diagnosing clashes across thousands of axioms requires isolating minimal conflicting subsets.

### Syntactic locality module extraction

Mature reference ontologies such as [ChEBI](https://www.ebi.ac.uk/chebi/) (Chemical Entities of Biological Interest) or [SNOMED CT](https://www.snomed.org/) (Systematized Nomenclature of Medicine Clinical Terms) contain hundreds of thousands of classes and axioms. Pulling an entire upstream file via `owl:imports` when a local application references only twenty terms bloats classification latency, clutters user interfaces, and exposes local releases to unrelated upstream edits.

A naive shortcut extracts a 1-hop or 2-hop graph neighborhood around the twenty target IRIs. That heuristic is **logically unsound**: omitting an intermediate property chain, an equivalence definition, or a disjointness axiom three hops away silently drops valid entailments or hides contradictions.

**Syntactic Locality Module Extraction (SLME)** slices an ontology with a formal guarantee (see [Del Vescovo et al.](https://ceur-ws.org/Vol-875/regular_paper_4.pdf)). Given an ontology $\mathcal{O}$ and a **seed signature** $\Sigma$ of relevant IRIs, SLME extracts a subset $\mathcal{M} \subseteq \mathcal{O}$ preserving every OWL 2 DL entailment built from $\Sigma$: for any axiom $\alpha$ over $\Sigma$, $\mathcal{M} \models \alpha$ if and only if $\mathcal{O} \models \alpha$.

SLME runs in polynomial time without a full DL reasoner by checking each axiom's syntax. Under **bottom locality** ($\bot$), classes and properties outside the module signature are treated as empty sets; under **top locality** ($\top$), they are treated as universal sets (named individuals are never substituted).

An axiom is dropped only when the syntactic test proves it is a tautology (always trivially true regardless of the remaining terms) under that substitution, keeping every axiom that could affect a seed entailment.

![Comparison of BOT, TOP, and STAR locality modules over seed M and X, contrasting STAR's preserving core against an unsound 1-hop slice](../images/learn-slme-modules.svg)

Three module variants serve distinct alignment jobs:

- **BOT ($\bot$-locality) module:** preserves axioms that subsume seed entities (upward superclasses, existential restrictions, and disjointness). Use BOT when importing a small slice of a large upstream ontology so local subclasses inherit upstream definitions.
- **TOP ($\top$-locality) module:** preserves axioms subsumed by seed entities (downward subclasses and specializations). Use TOP when importing a grouping class together with its descendants.
- **STAR ($\top\bot^*$-locality) module:** alternates BOT and TOP passes to a fixed point, yielding a subset of both that preserves every entailment and justification over the seed signature.

Because syntactic locality is a sufficient test, `STAR` is not always globally minimal: an ontology containing only $A \equiv B$ with seed $\{A\}$ retains $A \equiv B$ even though the empty ontology preserves every consequence over $\{A\}$.

| Module | Preserved direction | Relative size | Use case |
|---|---|---|---|
| `BOT` ($\bot$) | Upward (superclasses and upward axioms). | Moderate. | Importing upstream definitions for local terms. |
| `TOP` ($\top$) | Downward (subclasses and specializations). | Often large for high-level roots. | Pulling a branch of descendants beneath a seed. |
| `STAR` ($\top\bot^*$) | Alternating BOT/TOP fixed point over seed signature. | Smallest of the three locality variants (not always globally minimal). | Compact self-contained import and justification slicing. |

### Unsatisfiable classes and justifications

When two aligned ontologies clash, the classifier reports unsatisfiable classes ($C \sqsubseteq \bot$) or an inconsistent knowledge base. Resolving those errors efficiently depends on separating root defects from cascading noise. Suppose the supply-chain ontology also defines `sbom:ZeroDayDisclosure` as a specialized subclass of `sbom:Disclosure` and uses `sbom:triggeredBy` to link an emergency release freeze to the disclosure process that caused it:

- **Root versus derived unsatisfiability:** if `sbom:Disclosure` becomes unsatisfiable, every subclass such as `sbom:ZeroDayDisclosure` collapses to $\bot$, along with any class constrained by an existential restriction such as $\exists \text{triggeredBy}.\text{Disclosure}$, because an existential restriction requires at least one filler.

  A universal restriction alone ($\forall \text{triggeredBy}.\text{Disclosure}$) remains satisfiable because an individual with no matching edges satisfies it vacuously. Always repair **root unsatisfiable classes** first, because fixing one root often restores dozens of derived classes at once.
- **Justifications and MUPS:** a **justification**, also called a **Minimal Unsatisfiability-Preserving Subset (MUPS)** for an unsatisfiable class $C$ ([Horridge, Parsia, and Sattler, 2008](https://doi.org/10.1007/978-3-540-88564-1_21)), is an inclusion-minimal subset of axioms $\mathcal{J} \subseteq \mathcal{O}$ such that $\mathcal{J} \models C \sqsubseteq \bot$ and removing any single axiom from $\mathcal{J}$ makes $C$ satisfiable again.

For the colliding `sbom:Disclosure` and `cdx:Disclosure` example aligned to BFO above, a classifier extracts one six-axiom justification pinning down the conflict:

```text
Justification 1 for sbom:Disclosure SubClassOf owl:Nothing (6 axioms):
  1. SubClassOf(sbom:Disclosure bfo:BFO_0000015)          [sbom alignment]
  2. SubClassOf(bfo:BFO_0000015 bfo:BFO_0000003)          [Process -> Occurrent]
  3. SubClassOf(cdx:Disclosure bfo:BFO_0000031)           [cdx alignment]
  4. SubClassOf(bfo:BFO_0000031 bfo:BFO_0000002)          [GDC -> Continuant]
  5. DisjointClasses(bfo:BFO_0000002 bfo:BFO_0000003)     [Continuant disjoint from Occurrent]
  6. EquivalentClasses(sbom:Disclosure cdx:Disclosure)    [faulty bridge]
```

Every axiom in the list is required to derive $\bot$, and removing axiom 6 (the faulty bridge) breaks the contradiction while keeping both domain alignments intact. An unsatisfiable class can have **multiple** distinct justifications when several independent paths contradict, so teams reclassify after each edit until no unsatisfiable classes remain.

## Lifecycle and governance

An alignment that passes classification today will drift as upstream vocabularies evolve unless imports, identifiers, deprecations, and diffs follow repeatable governance rules.

### Versioned imports and persistent IRIs

OWL 2 headers separate an ontology's ongoing identity (**ontology IRI**) from a specific release (**[`owl:versionIRI`](https://www.w3.org/TR/owl2-syntax/#Ontology_IRI_and_Version_IRI)**). A version IRI alone does not guarantee immutability, because a remote server can overwrite the file at that URL.

Reproducible builds therefore pin `owl:imports` to version IRIs, mirror the import closure locally, resolve imports through an **[OASIS XML catalog](https://www.oasis-open.org/committees/download.php/14809/xml-catalogs.html)** (`catalog-v001.xml`, a standard lookup file mapping remote ontology IRIs to local copies) or explicit import map, and verify stored artifact checksums:

```turtle
PREFIX owl:     <http://www.w3.org/2002/07/owl#>
PREFIX dcterms: <http://purl.org/dc/terms/>

<https://example.org/sbom/ontology/bridge> a owl:Ontology ;
    owl:versionIRI <https://example.org/sbom/ontology/bridge/2026-10-01> ;
    dcterms:title "SBOM, SPDX, CycloneDX, and OSV Alignment Bridge"@en ;
    owl:imports <http://purl.obolibrary.org/obo/bfo/2020/bfo-core.owl> ,
                <https://example.org/sbom/ontology/2026-09-15> ,
                <https://example.org/cyclonedx/ontology/2026-09-20> .
```

Long-lived vocabularies also depend on identifier stability. Human-readable IRIs (`sbom:HighRiskLibrary`) create pressure to rename terms when security terminology evolves, or leave misleading names behind when kept frozen.

Consortia such as the [Open Biological and Biomedical Ontology (OBO) Foundry](https://obofoundry.org/) mint **opaque persistent IRIs** (`sbom:SBOM_0001042`) and put display names in `rdfs:label` and synonym annotations so wording edits never break identifier-based queries, though queries matching an exact `rdfs:label` string can still break.

### Deprecation and replacement

Published IRIs are permanent public contracts. Deleting an obsolete class leaves dangling references in downstream graphs, and reusing a retired IRI for a new concept silently corrupts historical data written against earlier versions.

Safe deprecation keeps the IRI resolvable while removing it from active logical hierarchies:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX obo:  <http://purl.obolibrary.org/obo/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

sbom:LegacyDependency a owl:Class ;
    owl:deprecated true ;
    rdfs:label "obsolete legacy dependency"@en ;
    rdfs:comment "Replaced by sbom:Library after component hierarchy revision."@en ;
    obo:IAO_0100001 sbom:Library .
```

Setting `owl:deprecated true` signals tools and search indexes to demote the term, while stripping its logical `rdfs:subClassOf` and `owl:equivalentClass` axioms prevents it from polluting inferred trees.

Linking the retired class to its successor with `obo:IAO_0100001` ("term replaced by" from the [Information Artifact Ontology](https://obofoundry.org/ontology/iao.html), or `dcterms:isReplacedBy` from [Dublin Core Terms](https://www.dublincore.org/specifications/dublin-core/dcmi-terms/) outside OBO) gives downstream migrations a machine-readable upgrade path. In Sparkles, the deprecation refactor adds `owl:deprecated` and `obo:IAO_0100001` while retaining existing logical triples, so removing subclass or equivalence axioms requires a separate axiom edit.

> **Check your intuition:** An ontology maintainer deletes `sbom:LegacyDependency` from the next release and immediately mints the same IRI for a new security advisory class. Local classification passes with no errors. What breaks downstream?

<details>
<summary>Reveal answer</summary>

Reusing `sbom:LegacyDependency` changes how every historical assertion and external alignment referencing that IRI is interpreted upon merge, reclassifying old library dependency records as security advisories and corrupting historical queries. A disjointness violation does not follow automatically from reuse alone; it occurs whenever an assertion or inference also places one of those same individuals in a class declared disjoint from the new security advisory class (such as a software component class retained from an older graph).

</details>

### Asserted vs. inferred diffs

Plain text diffs of Turtle or RDF/XML files review syntax, whereas ontology maintenance depends on logical consequence. Structural and semantic diffs catch different regressions:

- **Asserted (structural) diff:** lists exact OWL axioms added or removed between two commits, ignoring serialization noise such as prefix order, formatting, or blank-node numbering.
- **Inferred (semantic) diff:** classifies both revisions and compares the resulting taxonomies, exposing newly inferred superclasses, dropped parent edges, unexpected equivalences, and newly unsatisfiable classes. A single edited property chain or disjointness axiom can reclassify hundreds of classes without modifying any of their asserted definitions.

A production alignment workflow combines five practices:

1. Align independent ontologies under a shared upper ontology such as BFO.
2. Record candidate links in SSSOM before promoting vetted links into one-way bridge graphs.
3. Extract SLME locality modules instead of importing monolithic upstream ontologies.
4. Pin releases with `owl:versionIRI` and local import catalogs.
5. Gate protected branches on strict classification, conservativity checks, semantic diffs, and SHACL validation.

## In Sparkles

Sparkles supports ontology imports, locality module extraction, unsatisfiability justifications, semantic diffs, safe deprecation refactors, and governed vocabulary releases in one engine:

- **Formats, import maps, and OASIS catalogs:** load OWL 2 ontologies in Turtle, [Functional-Style Syntax](https://www.w3.org/TR/owl2-syntax/), [Manchester Syntax](https://www.w3.org/TR/owl2-manchester-syntax/), [OWL/XML](https://www.w3.org/TR/owl2-xml-serialization/), [OBO 1.4](https://owlcollab.github.io/oboformat/doc/obo-syntax.html), and [OBO Graphs JSON](https://github.com/geneontology/obographs). Datasets maintain a shared import map, accept OASIS XML catalog uploads, and refresh remote imports under the server's outbound URL policy.
- **SLME locality modules:** extract `star`, `bot`, or `top` locality modules over a seed signature from the CLI or HTTP API, or pass `--evaluate` to compare entailment recall against other slicing strategies.

Against a standalone ontology file containing the alignment axioms (or against a local store's default graph with `--store`, using `--graph` when axioms live in named graphs), extract a bottom-locality module to keep the seed class and its upward superclass definitions:

```sh
sparkles graph ontology module --input ./sbom-alignment.ttl \
  --seed https://example.org/sbom#Disclosure --kind bot \
  --annotations > disclosure-module.ofn
```

- **Strict classification and unsatisfiability debugging:** pass `--strict` to `graph reason classify` so any run that would omit or partially apply an axiom fails with an error instead of returning an incomplete taxonomy.

  Write the bottom-locality module of unsatisfiable classes with `--dump-unsatisfiable` on `graph ontology reason`, and inspect checked minimal supports via the classification justification query or **Why?** in the browser Ontology Workbench.
- **Deprecation and hierarchy diffs:** preview and commit graph-scoped deprecation refactors that add `owl:deprecated` and `obo:IAO_0100001` while retaining existing logical triples, leaving logical axiom removal to a separate edit. Use the Workbench **Diff** tab to compare asserted and inferred hierarchies within a single revision, and use the separate semantic diff operation to compare classified hierarchies across commits or branches.
- **Governed change requests:** gate protected release branches on `chk:UnsatisfiableClassesCheck`, `chk:ConservativityCheck`, and role-separated vocabulary change requests at `/ui/workbench/change-requests`.

Server HTTP endpoints cover the full alignment and governance lifecycle:

```http
GET   /api/v1/datasets/{ds}/ontology/imports
POST  /api/v1/datasets/{ds}/ontology/imports/catalog
POST  /api/v1/datasets/{ds}/ontology/imports/fetch
POST  /api/v1/datasets/{ds}/ontology/module
GET   /api/v1/datasets/{ds}/ontology/classification
        ?at=commit:N&resultId={id}&about={iri}&justify=<owl:Nothing-encoded>
GET   /api/v1/datasets/{ds}/ontology/diff?from={rev}&semantic=true
POST  /api/v1/datasets/{ds}/ontology/axioms
PUT   /api/v1/datasets/{ds}/vocabularies/{id}
POST  /api/v1/datasets/{ds}/change-requests
```

Unsatisfiability justifications on the classification route use the default status part with `at=commit:N`, `resultId`, and `about`, passing the URL-encoded form of `http://www.w3.org/2002/07/owl#Nothing` as the justify target.

On the semantic diff route, `from` names the earlier commit or snapshot selector while `to` defaults to `HEAD`.

In the browser Ontology Workbench, the **Diff** tab marks newly inferred superclasses directly inside the asserted class tree beside **Why?** justification links:

![Ontology workbench Diff view showing Asserted vs. Inferred Diff with Professor marked as an inferred subclass of Teacher beside Why? justification links](../images/ontology-diff.png)

See [OWL 2 classification](../features/owl-classification.md), [Ontology and schema workbench](../features/ui-ontology-workbench.md), [SHACL, ShEx, and write guards](../features/validation-and-guards.md), and [Versions and branches](../features/versions-and-branches.md) for full CLI, HTTP, and workbench workflows.

Continue to [Applied use cases](use-cases/README.md) to see how RDF 1.2, SPARQL, OWL 2 reasoning, SHACL/ShEx validation, and ontology alignment combine across five end-to-end engineering architectures.

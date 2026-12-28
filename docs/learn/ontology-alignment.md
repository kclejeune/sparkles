---
description: Learn ontology alignment from first principles, covering semantic collisions, Basic Formal Ontology (BFO), SSSOM and SKOS mappings, subclass bridges, syntactic locality modules, unsatisfiability justifications, and vocabulary governance.
---

# 7. Ontology alignment

Independent teams rarely coordinate their schemas before building knowledge graphs. A platform engineering group models deployed services and live outages, a finance group models commercial service contracts and support tickets, and an external standards consortium publishes a regulatory vocabulary. Merging those RDF graphs by set union succeeds syntactically because IRIs do not collide, yet reasoning over the combined graph breaks as soon as two teams equate terms whose labels match while their underlying categories conflict.

**Ontology alignment** is the discipline of connecting independently authored vocabularies without corrupting their logical consequences. Safe alignment combines five practices: grounding domain classes under a shared upper ontology whose disjointness catches category errors early, choosing the weakest mapping relation on a spectrum from reviewable metadata to strict equivalence, importing minimal logical slices instead of monolithic upstream files, isolating conflicts with minimal justifications, and governing shared identifiers across versions.

Three vocabularies ground every example in this chapter:

- **Operations ontology (`ops:`, `https://ops.example/`):** carried forward from Chapters 1 through 6, where `ops:Service` denotes a deployed software component and `ops:Incident` denotes an active outage process.
- **Vendor billing ontology (`fin:`, `https://finance.example/`):** models commercial contracts (`fin:Service`) and customer support ticket records (`fin:Incident`).
- **Compliance vocabulary (`reg:`, `https://compliance.example/`):** defines regulated data repositories (`reg:PersonalDataRepository` and `reg:RegulatedDataRepository`) used in audit reporting.

## Ontology collisions

Combining two ontologies fails for two distinct reasons: surface labels obscure incompatible worldviews, and naive equivalence axioms export every logical commitment of one ontology into the other.

### Label mismatches and category clashes

Lexical matching aligns terms by string similarity on `rdfs:label` or local names. Two common pitfalls defeat string matching:

- **Homonyms (same label, different category):** both `ops:Service` and `fin:Service` carry the label "Service", yet one denotes a running software process while the other denotes a commercial SKU. Similarly, `ops:Incident` denotes an outage unfolding over time while `fin:Incident` denotes a structured ticket document stored in a tracker.
- **Synonyms (different identifiers, same domain concept):** one catalog names a storage tier `ops:PiiStore` while a compliance vocabulary names the same set of databases `reg:PersonalDataRepository`, hiding an overlap that lexical matching misses when labels diverge.

Deeper collisions stem from **ontological category mismatches**, where two teams model the same real-world phenomenon as different kinds of entities (illustrated below with clinical directory `clin:` and clinical trial `trial:` vocabularies alongside `ops:` and `fin:`):

- **Object versus role:** a hospital directory models `clin:Patient` as a permanent class of human beings, whereas a clinical trials ontology models `trial:Patient` as a temporary role a person holds only during care.
- **Process versus information record:** an operations monitor models `ops:Incident` as an event with a start time and duration, whereas a ticketing system models `fin:Incident` as a mutable document with an author and revision count.
- **Type versus instance:** one catalog models `ops:Postgres16` as a class of database installations, whereas a software bill of materials models it as a single named individual representing a release artifact.

### The equivalence trap

Faced with matching labels, a hasty integration links the two vocabularies directly using `owl:equivalentClass` (for classes) or `owl:sameAs` (for individuals). Both axioms are bidirectional equivalence relations: class equivalence asserts both *A* ⊑ *B* and *B* ⊑ *A*, while individual equality merges every asserted and inferred property of two individuals in both directions.

Consider what happens when `ops:` declares outages as events disjoint from documents, `fin:` declares support tickets as documents, and a naive alignment bridge equates the two `"Incident"` classes:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX fin:  <https://finance.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Operations ontology: incidents are outage events, disjoint from documents
ops:Incident rdfs:subClassOf ops:Event .
ops:Event owl:disjointWith ops:Document .

# Billing ontology: incidents are support ticket documents
fin:Incident rdfs:subClassOf ops:Document .

# Naive alignment bridge equating matching labels
ops:Incident owl:equivalentClass fin:Incident .
```

The bidirectional equivalence forces every `ops:Incident` to be a `fin:Incident`, hence an `ops:Document`, while also remaining an `ops:Event`. Because events and documents are mutually disjoint, no individual can satisfy both constraints simultaneously.

An OWL 2 classifier immediately marks both incident classes **unsatisfiable** (equivalent to `owl:Nothing`, written ⊥). If the ABox contains even one asserted incident such as `ops:inc-77 a ops:Incident`, the entire merged knowledge base becomes **inconsistent** and entails every statement by logical explosion.

Even without explicit disjointness, careless `owl:sameAs` links trigger cascading merges across datasets. Equating a running database cluster with its billing line item merges server CPU metrics with invoice approval dates, and transitivity spreads that conflation to every third dataset linked to either IRI.

Property reuse can trigger collisions without any equivalence axiom at all. In RDFS and OWL, multiple domain or range declarations on the same property intersect instead of taking a union, inferring membership in every declared class. Suppose both teams reuse one assignment property (`ops:assignedTo`): operations declares it from events to on-call teams, finance declares it from documents to billing accounts, and an operations graph assigns incident `ops:inc-77` to team `ops:team-alpha`:

```turtle
ops:assignedTo rdfs:domain ops:Event ;
               rdfs:range ops:OnCallTeam .
ops:assignedTo rdfs:domain ops:Document ;
               rdfs:range fin:BillingAccount .

ops:inc-77 ops:assignedTo ops:team-alpha .
```

Asserting that single triple infers `ops:inc-77` as both an event and a document, while inferring `ops:team-alpha` as both an on-call team and a billing account. RDFS alone derives those intersecting types silently; once paired with the earlier OWL disjointness axiom between `ops:Event` and `ops:Document`, an OWL classifier marks the merged graph inconsistent immediately.

## Upper ontologies and BFO

Preventing category clashes across dozens of domain vocabularies requires agreeing on high-level categories before domain modeling begins. An **upper ontology** (also called a top-level or foundational ontology) defines domain-independent building blocks such as physical objects, qualities, roles, information records, and processes, together with explicit disjointness axioms separating them.

### Continuants and occurrents in BFO

**[Basic Formal Ontology (BFO)](https://basic-formal-ontology.org/)**, standardized as **[ISO/IEC 21838-2](https://www.iso.org/standard/74572.html)**, is the most widely adopted upper ontology in scientific, biomedical, and industrial engineering knowledge graphs. BFO publishes opaque persistent IRIs under `http://purl.obolibrary.org/obo/` (for example, `BFO_0000002` for continuant and `BFO_0000003` for occurrent); readable names such as `bfo:Continuant` appear below for clarity.

Every entity under `bfo:Entity` (`BFO_0000001`) falls into exactly one of two mutually disjoint top-level branches:

- **Continuant (`BFO_0000002`):** an entity that persists through time while maintaining its identity and is wholly present at any instant it exists. A physical server, a database role, and a runbook document have no temporal parts.
- **Occurrent (`BFO_0000003`):** an entity that unfolds in time, marks the instantaneous start or end of an unfolding entity, or is a temporal or spatiotemporal region. Extended processes such as an outage, a deployment window, and a clinical visit have temporal parts (the first minute of an outage is a temporal part of that outage), whereas instantaneous process boundaries and zero-dimensional temporal instants occur at a single point in time without proper temporal parts.

The hierarchy below shows how BFO separates enduring bearers, dependent roles, copyable information artifacts, and occurrents, and where `ops:Incident` and `fin:Incident` land under it:

```mermaid
flowchart TD
    entity["bfo:Entity"] --> cont["bfo:Continuant"]
    entity --> occ["bfo:Occurrent"]
    cont -. "owl:disjointWith" .-> occ
    cont --> ic["Independent<br/>Continuant<br/>(host, human)"]
    cont --> sdc["Specifically<br/>Dependent<br/>Continuant"]
    cont --> gdc["Generically<br/>Dependent<br/>Continuant"]
    sdc --> qual["Quality<br/>(temp, capacity)"]
    sdc --> role["Role<br/>(patient, primary)"]
    sdc --> disp["Disposition<br/>(fragility)"]
    occ --> proc["Process"]
    occ --> bound["Boundary /<br/>Temporal /<br/>Spatiotemporal"]
    gdc --> finInc["fin:Incident<br/>(support ticket)"]
    proc --> opsInc["ops:Incident<br/>(live outage)"]
```

BFO subdivides continuants into three disjoint branches that separate bearers, attributes, and copyable information:

- **Independent continuant (`BFO_0000004`):** an entity that can exist on its own and bear qualities or roles, such as a human organism, a physical host machine, or a datacenter site.
- **Specifically dependent continuant (`BFO_0000020`):** an entity that inheres in one specific bearer and ceases to exist if that bearer is destroyed. This branch splits into **qualities** (`BFO_0000019`, fully exhibited in their bearer for as long as the quality exists, such as mass, memory capacity, or current temperature, though a quality need not persist for the bearer's entire lifetime) and **realizable entities**, which divide into **roles** (`BFO_0000023`, externally assigned and optional, such as a patient role or primary-replica role) and **dispositions** (`BFO_0000016`, grounded in internal physical makeup, such as fragility or a drug's active mechanism).
- **Generically dependent continuant (`BFO_0000031`):** a pattern or information artifact that depends on some physical bearer at any time, yet copies across bearers without losing identity, such as a runbook specification, a support ticket record, or a clinical diagnosis document.

Occurrents subdivide into four branches: **processes** (`BFO_0000015`, extended happenings such as an outage or surgical procedure), **process boundaries** (`BFO_0000035`, instantaneous start or end points), **temporal regions** (`BFO_0000008`, one-dimensional time intervals or zero-dimensional instants), and **spatiotemporal regions** (`BFO_0000011`, regions of spacetime occupied by processes).

Because `bfo:Continuant` and `bfo:Occurrent` are disjoint, any domain ontology that aligns its core classes beneath BFO inherits a built-in type checker across teams that have never met.

### Catching category errors with disjointness

When both the operations team and the billing team align their vocabularies to BFO independently, neither team needs to know the other's classes in advance:

```turtle
PREFIX bfo:  <http://purl.obolibrary.org/obo/>
PREFIX ops:  <https://ops.example/>
PREFIX fin:  <https://finance.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# BFO top-level disjointness and hierarchy (simplified excerpt)
# Continuant disjoint from Occurrent
bfo:BFO_0000002 owl:disjointWith bfo:BFO_0000003 .
# GenericallyDependentContinuant and Process branches
bfo:BFO_0000031 rdfs:subClassOf bfo:BFO_0000002 .
bfo:BFO_0000015 rdfs:subClassOf bfo:BFO_0000003 .

# Independent domain alignments (outage process vs. ticket artifact)
ops:Incident rdfs:subClassOf bfo:BFO_0000015 .
fin:Incident rdfs:subClassOf bfo:BFO_0000031 .
```

Now suppose an integration script mistakenly asserts `ops:Incident owl:equivalentClass fin:Incident`. The OWL 2 classifier detects the disjointness clash automatically at the TBox level before any instance data enters production, flagging both classes unsatisfiable. Instead of equating the two classes, the teams relate them through an explicit domain predicate such as `fin:documentsOutage` (linking a ticket artifact to the outage process it describes).

> **Check your intuition:** A hospital ontology aligns to BFO and needs to represent patients. Should `clin:PatientRole` inherit from `bfo:Role` (a specifically dependent continuant borne by a person during care) or should `clin:Patient` be declared equivalent to `clin:Human`?
>
> **Answer:** Model `clin:PatientRole` under `bfo:Role`, or define a patient as a `clin:Human` bearing that role. Declaring `owl:equivalentClass` between patient and human guarantees identical class extensions in every model, entailing that every human is a patient and every patient is a human. That axiom alone does not formally express temporal permanence or equate the patient role with an independent continuant, yet it causes downstream modeling failures by classifying healthy non-patients as patients and applying care-only constraints to every human.

### DOLCE, PROV-O, SKOS, and Schema.org

BFO represents a realist, scientific upper ontology designed for strict OWL classification. Other widely deployed standard vocabularies make different ontological commitments to fit different workloads:

- **[DOLCE](https://www.loa.istc.cnr.it/dolce/overview.html) (Descriptive Ontology for Linguistic and Cognitive Engineering):** organizes categories around human cognition and language, distinguishing **endurants** (continuants), **perdurants** (occurrents), qualities, and social constructs such as legal organizations and contracts. Teams modeling cultural heritage, legal norms, or social artifacts often prefer DOLCE when social context matters as much as physical reality.
- **PROV-O (W3C Provenance Ontology):** provides a compact three-class provenance spine (`prov:Entity`, `prov:Activity`, `prov:Agent`) introduced in [Chapter 2](statements-and-provenance.md). PROV-O uses OWL 2 RL as its design baseline (with W3C PROV-O Appendix A identifying five union-domain and union-range axioms outside strict OWL 2 RL), letting teams track lineage, derivation, and revision history without committing to a full philosophical upper ontology.
- **SKOS (Simple Knowledge Organization System):** organizes controlled vocabularies as concept schemes (`skos:ConceptScheme`) containing concepts (`skos:Concept`) linked by `skos:broader` and `skos:narrower` for search facets and thesauri, avoiding strict set-theoretic subclass entailments as covered in [Chapter 4](vocabularies-and-ontologies.md).
- **[Schema.org](https://schema.org/):** serves web publishing and heterogeneous search markup by replacing `rdfs:domain` and `rdfs:range` with advisory `schema:domainIncludes` and `schema:rangeIncludes` annotations. Those annotations carry zero formal RDFS or OWL entailment, preventing unintended type inference when thousands of publishers reuse properties loosely across domains.

| Standard | Stance | Entailment | Best fit |
|---|---|---|---|
| BFO (ISO/IEC 21838-2) | Realist upper ontology (continuant vs. occurrent). | Strict OWL disjointness across top branches. | Biomedical, scientific, and industrial engineering. |
| DOLCE | Cognitive and linguistic foundational ontology. | Formal axiomatic categories for social constructs. | Cultural heritage, legal, and socio-technical models. |
| PROV-O | Lightweight W3C provenance upper model. | OWL 2 RL design baseline (five union domain/range axioms outside RL). | Audit trails, data pipelines, and agent claims. |
| SKOS | Editorial concept schemes and thesauri. | Non-subsumptive hierarchy and cross-scheme links. | Taxonomies, search facets, and synonym control. |
| Schema.org | Permissive web markup vocabulary. | Advisory `domainIncludes`; no RDFS type entailment. | Public web metadata and loose cross-site search. |

## The mapping spectrum

Aligning two ontologies does not require choosing between complete isolation and strict `owl:equivalentClass`. Alignment tools form a graduated spectrum ordered from non-entailing metadata records to full logical equivalence. Selecting the weakest mechanism that satisfies downstream queries limits the blast radius of every cross-ontology link.

```mermaid
flowchart TD
    q1{"Same upper-ontology<br/>category?"} -->|"No"| r1["Domain predicate or<br/>skos:relatedMatch"]
    q1 -->|"Yes"| q2{"Vetted for<br/>logical reasoning?"}
    q2 -->|"No"| r2["SSSOM record +<br/>skos:closeMatch"]
    q2 -->|"Yes"| q3{"Exact identity or<br/>co-extensive classes?"}
    q3 -->|"Yes (classes)"| r4["owl:equivalentClass<br/>+ strict gate"]
    q3 -->|"Yes (individuals)"| r5["owl:sameAs<br/>+ strict gate"]
    q3 -->|"No"| q4{"One class subsumes<br/>the other (A ⊑ B)?"}
    q4 -->|"Yes"| r3["One-way rdfs:subClassOf<br/>bridge + classify"]
    q4 -->|"No (overlap only)"| r6["SSSOM + skos:closeMatch<br/>(no class subsumption)"]
```

### Soft mappings with SSSOM and SKOS

When teams first map two vocabularies, many correspondences are approximate, generated by lexical heuristics, or still awaiting domain review. Recording those links directly as OWL equivalence axioms pollutes reasoning immediately. Two W3C and community standards keep soft mappings safe:

- **SKOS exact and close matches:** SKOS mapping predicates are OWL object properties under `skos:mappingRelation`, carrying formal subproperty, symmetry, transitivity, and disjointness entailments without asserting OWL class equivalence or `owl:sameAs`. In the W3C SKOS Reference, `skos:exactMatch` is symmetric, transitive, and disjoint with hierarchical and associative mapping links, expressing high-confidence interchangeability across schemes without asserting individual identity; `skos:closeMatch` is symmetric and intentionally non-transitive so approximate matches do not chain (*A* ≈ *B* and *B* ≈ *C* does not entail *A* ≈ *C*).
- **SKOS hierarchical and associative matches:** `skos:broadMatch` and `skos:narrowMatch` are mutual OWL inverse object properties specializing the broader and narrower concept hierarchy, while `skos:relatedMatch` is symmetric and inherits the disjointness between associative and transitive hierarchical relations, keeping editorial links separate from formal class subsumption.
- **[SSSOM](https://mapping-commons.github.io/sssom/) (Simple Standard for Sharing Ontological Mappings):** standardizes mappings as governed metadata records in a portable TSV format (with JSON and RDF serializations) paired with a YAML mapping-set header declaring metadata and custom CURIE prefixes.

Every SSSOM row requires four slots: `subject_id`, `predicate_id`, `object_id`, and `mapping_justification` (using standardized terms from the SEMAPV vocabulary).

Optional metadata slots such as `confidence` (from 0.0 to 1.0), `author_id`, and `mapping_date` record provenance and review strength. The SSSOM TSV excerpt below omits the YAML mapping-set header, custom CURIE prefix declarations, and optional trailing columns to show the four required slots for two candidate mappings without asserting any OWL logical axiom:

```text
subject_id	predicate_id	object_id	mapping_justification
ops:Incident	skos:relatedMatch	fin:Incident	semapv:ManualMappingCuration
ops:PiiStore	skos:closeMatch	reg:RegulatedDataRepository	semapv:LexicalMatching
```

Because SSSOM stores mapping justification beside every link, along with confidence when supplied, downstream pipelines can use unreviewed lexical matches for search expansion while promoting only manually curated, high-confidence rows into logical bridge axioms.

### One-way bridging with subclass axioms

Once a correspondence is vetted for logical reasoning, a dedicated **bridge ontology** (or separate bridge named graph) imports both source ontologies without editing either upstream file and links local classes upward using one-way `rdfs:subClassOf` axioms:

```turtle
PREFIX bfo:  <http://purl.obolibrary.org/obo/>
PREFIX ops:  <https://ops.example/>
PREFIX reg:  <https://compliance.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# One-way bridge axioms in a dedicated alignment graph
ops:PiiStore rdfs:subClassOf reg:RegulatedDataRepository .
ops:Incident rdfs:subClassOf bfo:BFO_0000015 .
```

One-way subclass bridging is directional: asserting *A* ⊑ *B* alone does not entail *B* ⊑ *A*, so every `ops:PiiStore` inherits compliance axioms attached to `reg:RegulatedDataRepository` without imposing operations-specific constraints on unrelated compliance classes. That single axiom does not introduce a reverse entailment by itself, yet it does **not** guarantee conservativity (and other axioms can still entail the reverse inclusion). Suppose a source ontology asserts *A* ⊑ *C*, a target ontology asserts *B* ⊑ *D*, a shared upper ontology declares *C* ⊓ *D* ⊑ ⊥, and a one-way bridge adds *A* ⊑ *B*. The bridge entails *A* ⊑ *C* ⊓ *D*, making *A* unsatisfiable even without an equivalence axiom. Subclass bridges therefore require the same classification and conservativity checks as equivalence bridges.

### Strict equivalence and classification checks

Full logical equivalence (`owl:equivalentClass` for classes, `owl:sameAs` for individuals) is reserved for two situations:

- **Intensional definitions inside one ontology:** defining a named class by necessary and sufficient logical conditions (such as defining a cardiac disorder as any disorder located in the heart in [Biomedical ontologies](use-cases/biomedical-ontology.md)) so a classifier places matching subclasses automatically.
- **Co-extensive cross-ontology identity:** merging two classes or individuals whose maintainers agree they share the exact same domain scope and extension under every intended model.

Before landing any logical bridge, whether one-way `rdfs:subClassOf` or bidirectional `owl:equivalentClass` and `owl:sameAs`, run an OWL 2 classifier over the union of both source ontologies and the bridge. Two gates catch most alignment defects: zero classes become unsatisfiable (`⊥`), and no new subsumptions appear among existing named classes within either source ontology. That named-class subsumption check is fast and actionable, though it is narrower than full logical conservativity (which forbids any new entailment over a source ontology's signature, including complex class expressions or property axioms).

| Mechanism | Entailment | Main risk | Placement |
|---|---|---|---|
| SSSOM record | None until promoted. | Stale unreviewed mappings. | Mapping TSV or review metadata graph. |
| SKOS mapping (`closeMatch`, `broadMatch`) | OWL object properties (symmetry, inverse, disjointness); no class equivalence. | Mistaking `exactMatch` for `owl:sameAs` or class equivalence. | Cross-scheme thesaurus or browse layer. |
| One-way `rdfs:subClassOf` bridge | Directional inheritance (`A ⊑ B`). | Non-conservative clashes or overly broad parents. | Dedicated bridge graph or bridge ontology. |
| `owl:equivalentClass` / `owl:sameAs` | Bidirectional identity (`A ≡ B`). | Cascading disjointness clashes or conflation. | Vetted release ontology after classification. |

## Modular imports and debugging

Integrating large external ontologies introduces two operational hazards: importing far more axioms than a domain needs, and diagnosing the exact conflicting axioms when a merged graph breaks classification.

### Syntactic locality module extraction

Mature reference ontologies such as ChEBI or SNOMED CT contain hundreds of thousands of classes and axioms. Pulling an entire upstream file via `owl:imports` when a local application references only twenty terms bloats classification latency, clutters user interfaces, and exposes local releases to unrelated upstream edits.

A naive shortcut extracts a 1-hop or 2-hop graph neighborhood around the twenty target IRIs. That heuristic is **logically unsound**: omitting an intermediate property chain, an equivalence definition, or a disjointness axiom three hops away silently drops valid entailments or hides contradictions.

**Syntactic Locality Module Extraction (SLME)** solves slicing with a formal mathematical guarantee (see [Del Vescovo et al.](https://ceur-ws.org/Vol-875/regular_paper_4.pdf) on syntactic versus semantic locality). Given a full ontology *O* and a **seed signature** Σ (the set of class, property, and individual IRIs the local project cares about), SLME computes a subset of axioms *M* ⊆ *O* that preserves every OWL 2 DL entailment built from Σ: for every axiom α whose entities lie in Σ, *M* entails α if and only if *O* entails α.

SLME achieves this in polynomial time without running a full DL reasoner by applying sufficient **syntactic locality** grammar tests over each axiom's structure. Under **bottom locality** (`⊥`), classes and properties outside the current module signature are interpreted as empty sets (empty classes and empty binary relations); under **top locality** (`⊤`), they are interpreted as universal sets (the full domain for classes and the universal Cartesian product for properties). Named individuals are not substituted with `owl:Nothing` or `owl:Thing`. An axiom is discarded only when the structural test proves it becomes a tautology under that interpretation, so any axiom that could contribute to a seed entailment is retained.

![Comparison of BOT, TOP, and STAR locality modules over seed M and X, contrasting STAR's preserving core against an unsound 1-hop slice](../images/learn-slme-modules.svg)

Three module variants serve distinct alignment jobs:

- **BOT (`⊥`-locality) module:** preserves every axiom that seed entities are subsumed by (upward superclasses, existential restrictions, and disjointness needed to classify the seed). Use BOT when importing a small slice of a large upstream ontology so local subclasses inherit all upstream definitions.
- **TOP (`⊤`-locality) module:** preserves every axiom that seed entities subsume (downward subclasses and specializations). Use TOP when importing a high-level grouping class together with every specialized descendant underneath it.
- **STAR (`⊤⊥*`-locality) module:** alternates BOT and TOP passes until a fixed point is reached, yielding a module contained in both BOT and TOP that still preserves every entailment and every justification over the seed signature itself. Because syntactic locality is a sufficient test, `STAR` does not guarantee the globally smallest preserving subset: an ontology containing only *A* ≡ *B* with seed {*A*} retains *A* ≡ *B* through both BOT and TOP passes, even though the empty ontology preserves every consequence over {*A*}.

| Kind | Direction | Size | Use |
|---|---|---|---|
| `BOT` (`⊥`) | Upward (superclasses and upward axioms). | Moderate. | Importing upstream definitions for local terms. |
| `TOP` (`⊤`) | Downward (subclasses and specializations). | Often large for high-level roots. | Pulling a branch of descendants beneath a seed. |
| `STAR` (`⊤⊥*`) | Alternating BOT/TOP fixed point over seed signature. | Smallest of the three locality variants (not always globally minimal). | Compact self-contained import and justification slicing. |

### Unsatisfiable classes and justifications

When two aligned ontologies clash, the classifier reports unsatisfiable classes (`C ⊑ ⊥`) or an inconsistent knowledge base. Resolving those errors efficiently depends on separating root defects from cascading noise. Suppose the operations ontology also defines `ops:OutageIncident` as a specialized subclass of `ops:Incident` and uses `ops:triggeredBy` to link an automated alert to the incident that caused it:

- **Root versus derived unsatisfiability:** if `ops:Incident` becomes unsatisfiable, every subclass such as `ops:OutageIncident` collapses to ⊥, along with any class constrained by an existential restriction such as ∃*ops:triggeredBy*.*ops:Incident*, because an existential restriction requires at least one filler. A universal restriction alone (∀*ops:triggeredBy*.*ops:Incident*) remains satisfiable because an individual with zero matching edges satisfies it vacuously. Always repair **root unsatisfiable classes** first, because fixing one root often restores dozens of derived classes at once.
- **Justifications and MUPS:** a **justification**, also called a **Minimal Unsatisfiability-Preserving Subset (MUPS)** for an unsatisfiable class `C`, is an inclusion-minimal subset of axioms *J* ⊆ *O* such that *J* ⊨ `C ⊑ ⊥` and removing any single axiom from *J* makes `C` satisfiable again.

For the colliding `ops:Incident` and `fin:Incident` example aligned to BFO above, a classifier extracts one six-axiom justification pinning down the conflict:

```text
Justification 1 for ops:Incident SubClassOf owl:Nothing (6 axioms):
  1. SubClassOf(ops:Incident bfo:BFO_0000015)         [ops alignment]
  2. SubClassOf(bfo:BFO_0000015 bfo:BFO_0000003)      [Process -> Occurrent]
  3. SubClassOf(fin:Incident bfo:BFO_0000031)         [fin alignment]
  4. SubClassOf(bfo:BFO_0000031 bfo:BFO_0000002)      [GDC -> Continuant]
  5. DisjointClasses(bfo:BFO_0000002 bfo:BFO_0000003) [Continuant ⊥ Occurrent]
  6. EquivalentClasses(ops:Incident fin:Incident)     [faulty bridge]
```

Every axiom in the list is required to derive `⊥`, and removing axiom 6 (the faulty bridge) breaks the contradiction while keeping both domain alignments intact. An unsatisfiable class can have **multiple** distinct justifications when several independent paths contradict, so teams reclassify after each edit until zero unsatisfiable classes remain.

## Lifecycle and governance

An alignment that passes classification today will drift as upstream vocabularies evolve unless imports, identifiers, deprecations, and diffs follow repeatable governance rules.

### Versioned imports and persistent IRIs

OWL 2 ontology headers separate an ontology's ongoing identity (**ontology IRI**) from a release identifier (**`owl:versionIRI`**). Declaring a version IRI identifies a specific release without enforcing immutability by itself, because a remote host can still overwrite the file served at that address. Reproducible builds therefore pin `owl:imports` to version IRIs, mirror the complete import closure locally, resolve every import through a controlled local **OASIS XML catalog** (`catalog-v001.xml`) or explicit import map, and store immutable or checksum-verified artifacts:

```turtle
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX dcterms: <http://purl.org/dc/terms/>

<https://ops.example/ontology/bridge> a owl:Ontology ;
    owl:versionIRI <https://ops.example/ontology/bridge/2026-10-01> ;
    dcterms:title "Operations and Billing Alignment Bridge"@en ;
    owl:imports <http://purl.obolibrary.org/obo/bfo/2020/bfo-core.owl> ,
                <https://ops.example/ontology/2026-09-15> ,
                <https://finance.example/ontology/2026-09-20> .
```

For long-lived shared vocabularies, identifier stability matters as much as release pinning. Human-readable IRIs (`ops:BillingApiService`) can remain stable when maintainers refuse to rename them, yet they create pressure to rename identifiers whenever a team restructures or rebrands a concept, leaving misleading local names behind when they stay frozen. Mature consortia such as the [OBO Foundry](https://obofoundry.org/) avoid that coupling by minting **opaque persistent IRIs** (`ops:OPS_0001042`) and storing display names in `rdfs:label` and synonym annotations, so wording updates never tempt breaking renames or disrupt external queries.

### Safe deprecation and replacement

Published IRIs are permanent public contracts. Deleting an obsolete class leaves dangling references in downstream graphs, and reusing a retired IRI for a new concept silently corrupts historical data written against earlier versions.

Safe deprecation keeps the IRI resolvable while removing it from active logical hierarchies:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX obo:  <http://purl.obolibrary.org/obo/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:LegacyGateway a owl:Class ;
    owl:deprecated true ;
    rdfs:label "obsolete legacy gateway"@en ;
    rdfs:comment "Replaced by ops:ApiGateway after proxy consolidation."@en ;
    obo:IAO_0100001 ops:ApiGateway .
```

Setting `owl:deprecated true` signals tools and search indexes to demote the term, while stripping its logical `rdfs:subClassOf` and `owl:equivalentClass` axioms prevents it from polluting inferred trees.

Linking the retired class to its successor with `obo:IAO_0100001` ("term replaced by", or `dcterms:isReplacedBy` outside OBO) gives downstream migrations a machine-readable upgrade path. In Sparkles, the deprecation refactor adds `owl:deprecated` and `obo:IAO_0100001` while retaining existing logical triples, so removing subclass or equivalence axioms requires a separate axiom edit.

> **Check your intuition:** An ontology maintainer deletes `ops:LegacyGateway` from the next release and immediately mints the same IRI for a new hardware appliance class. Local classification passes with zero errors. What breaks downstream?
>
> **Answer:** Reusing `ops:LegacyGateway` changes how every historical assertion and external alignment referencing that IRI is interpreted upon merge, silently reclassifying old software proxies as hardware appliances and corrupting historical queries. A disjointness violation does not follow automatically from reuse alone; it occurs whenever an assertion or inference also places one of those same individuals in a class declared disjoint from the new hardware appliance class (such as a software component class retained from an older graph).

### Asserted versus inferred diffs and review

Plain text diffs of Turtle or RDF/XML files review syntax, whereas ontology maintenance depends on logical consequence. Two diff views catch different classes of regressions:

- **Asserted (structural) diff:** lists exact OWL axioms added or removed between two commits, ignoring serialization noise such as prefix order, formatting, or blank-node numbering.
- **Inferred (semantic) diff:** classifies both revisions and compares the resulting taxonomies, exposing newly inferred superclasses, dropped parent edges, unexpected equivalences, and newly unsatisfiable classes. A single edited property chain or disjointness axiom can reclassify hundreds of classes without modifying any of their asserted definitions.

Putting the entire chapter together produces a disciplined alignment pipeline for production knowledge graphs: align independently authored ontologies under a shared upper ontology such as BFO, capture candidate links in SSSOM before promoting vetted terms into one-way bridge graphs, extract SLME locality modules instead of importing monolithic upstream ontologies, pin versions via import catalogs, and gate protected release branches on strict classification, conservativity checks, semantic diffs, and SHACL metadata validation before merging change requests.

## In Sparkles

Sparkles supports ontology imports, locality module extraction, unsatisfiability justifications, semantic diffs, safe deprecation refactors, and governed vocabulary releases in one engine:

- **Formats, import maps, and OASIS catalogs:** load OWL 2 ontologies in Turtle, Functional-Style Syntax, Manchester Syntax, OWL/XML, OBO 1.4, and OBO Graphs JSON. Datasets maintain a shared import map, accept OASIS XML catalog uploads, and refresh remote imports under the server's outbound URL policy.
- **SLME locality modules:** extract `star`, `bot`, or `top` locality modules over a seed signature from the CLI or HTTP API, or pass `--evaluate` to compare entailment recall against other slicing strategies.

Against a standalone ontology file containing the alignment axioms (or against a local store's default graph with `--loc`, using `--graph` when axioms live in named graphs), extract a bottom-locality module to keep the seed class and its upward superclass definitions:

```sh
sparkles ontology module --file ./ops-alignment.ttl \
  --seed https://ops.example/Incident --kind bot \
  --annotations > incident-module.ofn
```

- **Strict classification and unsatisfiability debugging:** pass `--strict` to `sparkles ontology classify` so any run that would omit or partially apply an axiom fails with an error instead of returning an incomplete taxonomy, write the bottom-locality module of unsatisfiable classes with `--dump-unsatisfiable` on `sparkles ontology reason`, and inspect checked minimal supports via the classification justification query or **Why?** in the browser Ontology Workbench.
- **Deprecation and hierarchy diffs:** preview and commit graph-scoped deprecation refactors that add `owl:deprecated` and `obo:IAO_0100001` while retaining existing logical triples, leaving logical axiom removal to a separate edit. Use the Workbench **Diff** tab to compare asserted and inferred hierarchies within a single revision, and use the separate semantic diff operation to compare classified hierarchies across commits or branches.
- **Governed change requests:** gate protected release branches on `chk:UnsatisfiableClassesCheck`, `chk:ConservativityCheck`, and role-separated vocabulary change requests at `/ui/workbench/change-requests`.

Server HTTP endpoints cover the full alignment and governance lifecycle:

```http
GET   /$/ontology/{ds}/imports
POST  /$/ontology/{ds}/imports/catalog
POST  /$/ontology/{ds}/imports/fetch
POST  /$/ontology/{ds}/module
GET   /$/ontology/{ds}/classification
        ?at=commit:N&resultId={id}&about={iri}&justify=<owl:Nothing-encoded>
GET   /$/ontology/{ds}/diff?from={rev}&semantic=true
POST  /$/ontology/{ds}/axioms
PUT   /$/vocabularies/{ds}/{id}
POST  /$/change-requests/{ds}
```

Unsatisfiability justifications on the classification route use the default status part with `at=commit:N`, `resultId`, and `about`, passing the URL-encoded form of `http://www.w3.org/2002/07/owl#Nothing` as the justify target.

On the semantic diff route, `from` names the earlier commit or snapshot selector while `to` defaults to `HEAD`.

In the browser Ontology Workbench, the **Diff** tab marks newly inferred superclasses directly inside the asserted class tree beside **Why?** justification links:

![Ontology workbench Diff view showing Asserted vs. Inferred Diff with Professor marked as an inferred subclass of Teacher beside Why? justification links](../images/ontology-diff.png)

See [OWL 2 classification](../features/owl-classification.md), [Ontology and schema workbench](../features/ui-ontology-workbench.md), [SHACL, ShEx, and write guards](../features/validation-and-guards.md), and [Versions and branches](../features/versions-and-branches.md) for full CLI, HTTP, and workbench workflows.

Continue to [Chapter 8: Applied use cases](use-cases/README.md) to see how RDF 1.2, SPARQL, OWL 2 reasoning, SHACL/ShEx validation, and ontology alignment combine across five end-to-end engineering architectures.

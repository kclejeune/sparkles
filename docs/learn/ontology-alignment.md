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

Deeper collisions stem from **ontological category mismatches**, where two teams model the same real-world phenomenon as different kinds of entities:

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

## Upper ontologies and BFO

Preventing category clashes across dozens of domain vocabularies requires agreeing on high-level categories before domain modeling begins. An **upper ontology** (also called a top-level or foundational ontology) defines domain-independent building blocks such as physical objects, qualities, roles, information records, and processes, together with explicit disjointness axioms separating them.

### Continuants and occurrents in BFO

**Basic Formal Ontology (BFO)**, standardized as **ISO/IEC 21838-2**, is the most widely adopted upper ontology in scientific, biomedical, and industrial engineering knowledge graphs. BFO publishes opaque persistent IRIs under `http://purl.obolibrary.org/obo/` (for example, `BFO_0000002` for continuant and `BFO_0000003` for occurrent); readable names such as `bfo:Continuant` appear below for clarity.

Every entity under `bfo:Entity` (`BFO_0000001`) falls into exactly one of two mutually disjoint top-level branches:

- **Continuant (`BFO_0000002`):** an entity that persists through time while maintaining its identity and is wholly present at any instant it exists. A physical server, a database role, and a runbook document have no temporal parts.
- **Occurrent (`BFO_0000003`):** an entity that unfolds over time and has temporal parts. An outage, a deployment window, and a clinical visit happen over an interval; the first minute of an outage is a temporal part of the outage.

BFO subdivides continuants into three disjoint branches that separate bearers, attributes, and copyable information:

- **Independent continuant (`BFO_0000004`):** an entity that can exist on its own and bear qualities or roles, such as a human organism, a physical host machine, or a datacenter site.
- **Specifically dependent continuant (`BFO_0000020`):** an entity that inheres in one specific bearer and ceases to exist if that bearer is destroyed. This branch splits into **qualities** (`BFO_0000019`, always manifest when the bearer exists, such as mass or memory capacity) and **realizable entities**, which divide into **roles** (`BFO_0000023`, externally assigned and optional, such as a patient role or primary-replica role) and **dispositions** (`BFO_0000016`, grounded in internal physical makeup, such as fragility or a drug's active mechanism).
- **Generically dependent continuant (`BFO_0000031`):** a pattern or information artifact that depends on some physical bearer at any time, yet copies across bearers without losing identity, such as a runbook specification, a support ticket record, or a clinical diagnosis document.

Occurrents subdivide into **processes** (`BFO_0000015`, extended happenings such as an outage or surgical procedure), **process boundaries** (`BFO_0000035`, instantaneous start or end points), and **temporal regions** (`BFO_0000008`, time intervals or instants).

The hierarchy below shows how BFO separates enduring bearers, dependent roles, copyable information artifacts, and time-extended processes, and where `ops:Incident` and `fin:Incident` land under it:

```mermaid
flowchart TD
    entity["bfo:Entity"] --> cont["bfo:Continuant"]
    entity --> occ["bfo:Occurrent"]
    cont -. "owl:disjointWith" .-> occ
    cont --> ic["Independent Continuant (host, human)"]
    cont --> sdc["Specifically Dependent Continuant"]
    cont --> gdc["Generically Dependent Continuant"]
    sdc --> qual["Quality (temperature, capacity)"]
    sdc --> role["Role (patient role, primary role)"]
    sdc --> disp["Disposition (fragility)"]
    occ --> proc["Process"]
    occ --> bound["Process Boundary / Temporal Region"]
    gdc --> finInc["fin:Incident (support ticket record)"]
    proc --> opsInc["ops:Incident (live outage event)"]
```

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
bfo:BFO_0000002 owl:disjointWith bfo:BFO_0000003 .   # Continuant disjoint from Occurrent
bfo:BFO_0000031 rdfs:subClassOf bfo:BFO_0000002 .    # GenericallyDependentContinuant
bfo:BFO_0000015 rdfs:subClassOf bfo:BFO_0000003 .    # Process

# Independent domain alignments
ops:Incident rdfs:subClassOf bfo:BFO_0000015 .       # Outage is a Process
fin:Incident rdfs:subClassOf bfo:BFO_0000031 .       # Ticket is an Information Artifact
```

Now suppose an integration script mistakenly asserts `ops:Incident owl:equivalentClass fin:Incident`. The OWL 2 classifier detects the contradiction automatically at the TBox level before any instance data enters production, flagging both classes unsatisfiable. Instead of equating the two classes, the teams relate them through an explicit domain predicate such as `fin:documentsOutage` (linking a ticket artifact to the outage process it describes).

> **Check your intuition:** A hospital ontology aligns to BFO and needs to represent patients. Should `clin:PatientRole` inherit from `bfo:Role` (a specifically dependent continuant borne by a person during care) or should `clin:Patient` be declared equivalent to `clin:Human`?
>
> **Answer:** Model `clin:PatientRole` under `bfo:Role`, or define a patient as an instance of `clin:Human` that currently bears that role. Equating patient and human via `owl:equivalentClass` makes every person a patient permanently and collapses a time-bound role into an independent continuant.

### DOLCE, PROV-O, SKOS, and Schema.org

BFO represents a realist, scientific upper ontology designed for strict OWL classification. Other widely deployed standard vocabularies make different ontological commitments to fit different workloads:

- **DOLCE (Descriptive Ontology for Linguistic and Cognitive Engineering):** organizes categories around human cognition and language, distinguishing **endurants** (continuants), **perdurants** (occurrents), qualities, and social constructs such as legal organizations and contracts. Teams modeling cultural heritage, legal norms, or social artifacts often prefer DOLCE when social context matters as much as physical reality.
- **PROV-O (W3C Provenance Ontology):** provides a compact three-class provenance spine (`prov:Entity`, `prov:Activity`, `prov:Agent`) introduced in [Chapter 2](statements-and-provenance.md). Teams tracking lineage, derivation, and revision history adopt PROV-O without committing to a full philosophical upper ontology.
- **SKOS (Simple Knowledge Organization System):** models editorial concept schemes (`skos:Concept`) linked by `skos:broader` and `skos:narrower` for search facets and thesauri, avoiding strict set-theoretic subclass entailments as covered in [Chapter 4](vocabularies-and-ontologies.md).
- **Schema.org:** serves web publishing and heterogeneous search markup by replacing `rdfs:domain` and `rdfs:range` with advisory `schema:domainIncludes` and `schema:rangeIncludes` annotations. Those annotations carry zero formal RDFS or OWL entailment, preventing unintended type inference when thousands of publishers reuse properties loosely across domains.

| Standard | Ontological stance | Disjointness and entailment | Primary domain fit |
|---|---|---|---|
| BFO (ISO/IEC 21838-2) | Realist upper ontology (continuant vs. occurrent). | Strict OWL disjointness across top branches. | Biomedical, scientific, and industrial engineering. |
| DOLCE | Cognitive and linguistic foundational ontology. | Formal axiomatic categories for social constructs. | Cultural heritage, legal, and socio-technical models. |
| PROV-O | Lightweight W3C provenance upper model. | Minimal OWL 2 RL axioms for lineage and agents. | Audit trails, data pipelines, and agent claims. |
| SKOS | Editorial concept schemes and thesauri. | Non-subsumptive hierarchy and cross-scheme links. | Taxonomies, search facets, and synonym control. |
| Schema.org | Permissive web markup vocabulary. | Advisory `domainIncludes`; no RDFS type entailment. | Public web metadata and loose cross-site search. |

## The mapping spectrum

Aligning two ontologies does not require choosing between complete isolation and strict `owl:equivalentClass`. Alignment tools form a graduated spectrum ordered from non-entailing metadata records to full logical equivalence. Selecting the weakest mechanism that satisfies downstream queries limits the blast radius of every cross-ontology link.

### Soft mappings with SSSOM and SKOS

When teams first map two vocabularies, many correspondences are approximate, generated by lexical heuristics, or still awaiting domain review. Recording those links directly as OWL equivalence axioms pollutes reasoning immediately. Two W3C and community standards keep soft mappings safe:

- **SKOS exact and close matches:** link concepts across distinct schemes without triggering OWL class equivalence or `owl:sameAs`. In the W3C SKOS Reference, `skos:exactMatch` is symmetric and transitive for high-confidence cross-scheme identity, whereas `skos:closeMatch` is symmetric and intentionally **non-transitive** so approximate matches never chain into false identities (*A* ≈ *B* and *B* ≈ *C* does not entail *A* ≈ *C*).
- **SKOS hierarchical and associative matches:** record directional or loose cross-scheme links with `skos:broadMatch`, `skos:narrowMatch`, and `skos:relatedMatch`, keeping editorial relationships separate from formal subclass subsumption.
- **SSSOM (Simple Standard for Sharing Ontological Mappings):** standardizes mappings as governed metadata records in a portable TSV format (with JSON and RDF serializations). Each row captures the mapped pair, the mapping predicate, a standardized justification term (such as manual curation or lexical matching from the SEMAPV vocabulary), a numeric confidence score from `0.0` to `1.0`, author identity, and date.

The SSSOM table below records two candidate mappings between the operations, billing, and compliance vocabularies without asserting any OWL logical axiom:

```text
subject_id	predicate_id	object_id	mapping_justification	confidence	author_id
ops:Incident	skos:relatedMatch	fin:Incident	semapv:ManualMappingCuration	0.95	orcid:0000-0002-1825-0097
ops:PiiStore	skos:closeMatch	reg:RegulatedDataRepository	semapv:LexicalMatching	0.78	orcid:0000-0002-1825-0097
```

Because SSSOM stores justification and confidence beside every link, downstream pipelines can use unreviewed lexical matches for search expansion while promoting only manually curated, high-confidence rows into logical bridge axioms.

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

One-way subclass bridging is directional and conservative: every `ops:PiiStore` inherits all compliance axioms attached to `reg:RegulatedDataRepository`, while instances of `reg:RegulatedDataRepository` in other departments never inherit operations-specific constraints. Even if the compliance ontology adds a new subclass next quarter, the one-way bridge stays valid without modifying upstream files.

### Strict equivalence and classification checks

Full logical equivalence (`owl:equivalentClass` for classes, `owl:sameAs` for individuals) is reserved for two situations:

- **Intensional definitions inside one ontology:** defining a named class by necessary and sufficient logical conditions (such as defining a cardiac disorder as any disorder located in the heart in [Biomedical ontologies](use-cases/biomedical-ontology.md)) so a classifier places matching subclasses automatically.
- **Co-extensive cross-ontology identity:** merging two classes or individuals whose maintainers agree they share the exact same domain scope and extension under every intended model.

Before landing any `owl:equivalentClass` or `owl:sameAs` bridge, run an OWL 2 classifier over the union of both ontologies and the bridge. A safe equivalence passes two checks: zero classes become unsatisfiable (`⊥`), and no unintended subsumptions appear between existing classes of either source ontology (known as **conservativity**).

| Mechanism | Entailment strength | Primary failure mode | Typical placement |
|---|---|---|---|
| SSSOM record | None until promoted. | Stale unreviewed mappings. | Mapping TSV or review metadata graph. |
| SKOS mapping (`closeMatch`, `broadMatch`) | Non-OWL navigational link. | Mistaking `exactMatch` for OWL equivalence. | Cross-scheme thesaurus or browse layer. |
| One-way `rdfs:subClassOf` bridge | Directional inheritance (`A ⊑ B`). | Overly broad parent weakens precision. | Dedicated bridge graph or bridge ontology. |
| `owl:equivalentClass` / `owl:sameAs` | Bidirectional identity (`A ≡ B`). | Cascading disjointness clashes or conflation. | Vetted release ontology after classification. |

## Modular imports and debugging

Integrating large external ontologies introduces two operational hazards: importing far more axioms than a domain needs, and diagnosing the exact conflicting axioms when a merged graph breaks classification.

### Syntactic locality module extraction

Mature reference ontologies such as ChEBI or SNOMED CT contain hundreds of thousands of classes and axioms. Pulling an entire upstream file via `owl:imports` when a local application references only twenty terms bloats classification latency, clutters user interfaces, and exposes local releases to unrelated upstream edits.

A naive shortcut extracts a 1-hop or 2-hop graph neighborhood around the twenty target IRIs. That heuristic is **logically unsound**: omitting an intermediate property chain, an equivalence definition, or a disjointness axiom three hops away silently drops valid entailments or hides contradictions.

**Syntactic Locality Module Extraction (SLME)** solves slicing with a formal mathematical guarantee. Given a full ontology *O* and a **seed signature** Σ (the set of class, property, and individual IRIs the local project cares about), SLME computes a subset of axioms *M* ⊆ *O* that preserves every OWL 2 DL entailment built from Σ: for every axiom α whose entities lie in Σ, *M* entails α if and only if *O* entails α.

SLME achieves this in polynomial time without running a full DL reasoner by checking **syntactic locality**: an axiom is discarded only if replacing every entity outside the current module signature with `⊥` (`owl:Nothing`, **bottom locality**) or `⊤` (`owl:Thing`, **top locality**) turns that axiom into a tautology. Three module variants serve distinct alignment jobs:

- **BOT (`⊥`-locality) module:** preserves every axiom that seed entities are subsumed by (upward superclasses, existential restrictions, and disjointness needed to classify the seed). Use BOT when importing a small slice of a large upstream ontology so local subclasses inherit all upstream definitions.
- **TOP (`⊤`-locality) module:** preserves every axiom that seed entities subsume (downward subclasses and specializations). Use TOP when importing a high-level grouping class together with every specialized descendant underneath it.
- **STAR (`⊤⊥*`-locality) module:** alternates BOT and TOP passes until neither removes another axiom, yielding the smallest module contained in both BOT and TOP that still preserves every entailment and every justification over the seed signature itself.

| SLME kind | Preserved direction | Module size | Primary alignment use |
|---|---|---|---|
| `BOT` (`⊥`) | Upward (superclasses and upward axioms). | Moderate. | Importing upstream definitions for local terms. |
| `TOP` (`⊤`) | Downward (subclasses and specializations). | Often large for high-level roots. | Pulling a branch of descendants beneath a seed. |
| `STAR` (`⊤⊥*`) | Fixed point over seed signature. | Smallest preserving subset. | Minimal self-contained import and justification slicing. |

### Unsatisfiable classes and justifications

When two aligned ontologies clash, the classifier reports unsatisfiable classes (`C ⊑ ⊥`) or an inconsistent knowledge base. Resolving those errors efficiently depends on separating root defects from cascading noise.

- **Root versus derived unsatisfiability:** if `ops:Incident` becomes unsatisfiable, every subclass such as `ops:OutageIncident` and every class restricting an edge to it (∃*ops:triggeredBy*.*ops:Incident*) also collapses to ⊥. Always repair **root unsatisfiable classes** first, because fixing one root often restores dozens of derived classes at once.
- **Justifications and MUPS:** a **justification**, also called a **Minimal Unsatisfiability-Preserving Subset (MUPS)** for an unsatisfiable class `C`, is an inclusion-minimal subset of axioms *J* ⊆ *O* such that *J* ⊨ `C ⊑ ⊥` and removing any single axiom from *J* makes `C` satisfiable again.

For the colliding `ops:Incident` and `fin:Incident` example aligned to BFO above, a classifier extracts one six-axiom justification pinning down the conflict:

```text
Justification 1 for ops:Incident SubClassOf owl:Nothing (6 axioms):
  1. SubClassOf(ops:Incident bfo:BFO_0000015)          [ops alignment]
  2. SubClassOf(bfo:BFO_0000015 bfo:BFO_0000003)       [BFO: Process -> Occurrent]
  3. SubClassOf(fin:Incident bfo:BFO_0000031)          [fin alignment]
  4. SubClassOf(bfo:BFO_0000031 bfo:BFO_0000002)       [BFO: GDC -> Continuant]
  5. DisjointClasses(bfo:BFO_0000002 bfo:BFO_0000003)  [BFO: Continuant disjoint Occurrent]
  6. EquivalentClasses(ops:Incident fin:Incident)      [faulty bridge axiom]
```

Every axiom in the list is required to derive `⊥`, and removing axiom 6 (the faulty bridge) breaks the contradiction while keeping both domain alignments intact. An unsatisfiable class can have **multiple** distinct justifications when several independent paths contradict, so teams reclassify after each edit until zero unsatisfiable classes remain.

## Lifecycle and governance

An alignment that passes classification today will drift as upstream vocabularies evolve unless imports, identifiers, deprecations, and diffs follow repeatable governance rules.

### Versioned imports and persistent IRIs

OWL 2 ontology headers separate an ontology's ongoing identity (**ontology IRI**) from each immutable release snapshot (**`owl:versionIRI`**). Pinning `owl:imports` to specific version IRIs and resolving them through a local **OASIS XML catalog** (`catalog-v001.xml`) or explicit import map guarantees that builds never silently fetch mutated files over the network:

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

For long-lived shared vocabularies, identifier stability matters as much as release pinning. Embedding English words inside IRIs (`ops:BillingApiService`) forces breaking renames whenever a team restructures or rebrands a concept. Mature consortia such as the OBO Foundry mint **opaque persistent IRIs** (`ops:OPS_0001042`) and store human-readable names strictly in `rdfs:label` and synonym annotations, so wording updates never break external queries or imports.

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

Linking the retired class to its successor with `obo:IAO_0100001` ("term replaced by", or `dcterms:isReplacedBy` outside OBO) gives downstream migrations a machine-readable upgrade path.

> **Check your intuition:** An ontology maintainer deletes `ops:LegacyGateway` from the next release and immediately mints the same IRI for a new hardware appliance class. Local classification passes with zero errors. What breaks downstream?
>
> **Answer:** Every historical graph and external alignment still asserting `x a ops:LegacyGateway` silently reclassifies old software proxies as hardware appliances upon merge, corrupting historical queries and violating any disjointness rules attached to the new class.

### Asserted versus inferred diffs and review

Plain text diffs of Turtle or RDF/XML files review syntax, whereas ontology maintenance depends on logical consequence. Two diff views catch different classes of regressions:

- **Asserted (structural) diff:** lists exact OWL axioms added or removed between two commits, ignoring serialization noise such as prefix order, formatting, or blank-node numbering.
- **Inferred (semantic) diff:** classifies both revisions and compares the resulting taxonomies, exposing newly inferred superclasses, dropped parent edges, unexpected equivalences, and newly unsatisfiable classes. A single edited property chain or disjointness axiom can reclassify hundreds of classes without modifying any of their asserted definitions.

Putting the entire chapter together produces a disciplined alignment pipeline for production knowledge graphs: align independently authored ontologies under a shared upper ontology such as BFO, capture candidate links in SSSOM before promoting vetted terms into one-way bridge graphs, extract SLME locality modules instead of importing monolithic upstream ontologies, pin versions via import catalogs, and gate protected release branches on strict classification, conservativity checks, semantic diffs, and SHACL metadata validation before merging change requests.

## In Sparkles

Sparkles supports ontology imports, locality module extraction, unsatisfiability justifications, semantic diffs, safe deprecation refactors, and governed vocabulary releases in one engine:

- **Formats, import maps, and OASIS catalogs:** load OWL 2 ontologies in Turtle, Functional-Style Syntax, Manchester Syntax, OWL/XML, OBO 1.4, and OBO Graphs JSON. Datasets maintain a shared import map, accept OASIS XML catalog uploads, and refresh remote imports under the server's outbound URL policy.
- **SLME locality modules:** extract `star`, `bot`, or `top` locality modules over a seed signature from the CLI or HTTP API, or pass `--evaluate` to compare entailment recall against other slicing strategies:

```sh
sparkles ontology module --loc ./ops-book \
  --seed https://ops.example/Incident --kind star --annotations > incident-module.ofn
```

- **Unsatisfiability debugging and justifications:** classify ontologies strictly with `sparkles ontology classify`, write the bottom-locality module of unsatisfiable classes with `--dump-unsatisfiable` on `sparkles ontology reason`, and inspect checked minimal supports via the `justify` query parameter or **Why?** in the browser Ontology Workbench.
- **Deprecation, semantic diffs, and governed change requests:** preview and commit graph-scoped deprecation refactors recording `owl:deprecated` and `obo:IAO_0100001` links, compare classified hierarchy diffs across commits or branches via semantic diffs or the Workbench **Diff** tab, and gate protected release branches on `chk:UnsatisfiableClassesCheck`, `chk:ConservativityCheck`, and role-separated vocabulary change requests at `/ui/workbench/change-requests`.

Server HTTP endpoints cover the full alignment and governance lifecycle:

```http
GET   /$/ontology/{ds}/imports
POST  /$/ontology/{ds}/imports/catalog
POST  /$/ontology/{ds}/imports/fetch
POST  /$/ontology/{ds}/module
GET   /$/ontology/{ds}/classification?justify={iri}
GET   /$/ontology/{ds}/diff?semantic=true
POST  /$/ontology/{ds}/axioms
PUT   /$/vocabularies/{ds}/{id}
POST  /$/change-requests/{ds}
```

See [OWL 2 classification](../features/owl-classification.md), [Ontology and schema workbench](../features/ui-ontology-workbench.md), [SHACL, ShEx, and write guards](../features/validation-and-guards.md), and [Versions and branches](../features/versions-and-branches.md) for full CLI, HTTP, and workbench workflows.

Continue to [Chapter 8: Applied use cases](use-cases/README.md) to see how RDF 1.2, SPARQL, OWL 2 reasoning, SHACL/ShEx validation, and ontology alignment combine across five end-to-end engineering architectures.

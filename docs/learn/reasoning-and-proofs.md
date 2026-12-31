---
description: Learn how semantic reasoners execute RDFS, OWL 2 profiles (EL, QL, and RL), and full OWL 2 DL using Horn completion rules, query rewriting, forward chaining, tableaux, optimizations, and minimal justifications.
---

# Inference, profiles, and proofs

Declaring ontology axioms inside an RDF graph does not compute their consequences automatically: querying raw asserted triples still misses implied subclass memberships, property-chain links, entity equivalences, and logical contradictions until a **reasoner** (software that computes entailed facts, class hierarchies, and contradictions from data and ontology rules) evaluates them. Like a static type checker that deduces implicit types and rejects impossible definitions, a deterministic reasoner derives implied facts ($\mathcal{K} \vdash \alpha$), detects unsatisfiable classes or inconsistent datasets, and produces inspectable proofs.

[Logic foundations](logic-foundations.md) established model-theoretic entailment ($\mathcal{K} \models \alpha$), soundness, completeness, and the four complexity regimes spanning $\text{AC}^0$ to $\text{N2ExpTime}$. Because richer logic carries higher worst-case cost, W3C standardized three tractable [OWL 2 profiles](https://www.w3.org/TR/owl2-profiles/) (restricted subsets named EL, QL, and RL) beside RDFS and full OWL 2 DL ([W3C OWL 2 Overview](https://www.w3.org/TR/owl2-overview/)). OWL 2 EL classifies large schemas via Horn completion rules, OWL 2 QL rewrites queries without materialization, and OWL 2 RL derives a six-rule proof over `bio-kb.trig` and `bio:literature-feed` that `bio:asciminib` is an oncology candidate.

## RDFS and OWL 2 profiles

Each profile below solves a distinct modeling problem, executes a dedicated derivation strategy, and omits specific constructs to preserve its complexity guarantee from [Logic foundations](logic-foundations.md#reasoning-tasks-and-complexity-regimes).

### RDFS

RDFS provides lightweight vocabulary inheritance through `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, and `rdfs:range`.

On the pharmacology dataset, asserting `bio:stat5-pathway a bio:OncogenicPathway` alongside `bio:OncogenicPathway rdfs:subClassOf bio:ClinicalPathway` entails `bio:stat5-pathway a bio:ClinicalPathway` in $\text{PTIME}$ data complexity.

RDFS omits transitivity, inverse properties, property chains, `owl:sameAs`, disjointness, and class restrictions. It can never connect `bio:asciminib` across `bio:abl1-fusion` to `bio:stat5-pathway`, and outside recognized datatype clashes under D-entailment it cannot detect logical contradictions.

Choose RDFS for self-describing vocabularies and basic class/property hierarchies where ontological consistency checking and multi-hop rules are unneeded.

### OWL 2 EL

**OWL 2 EL** (Existential Logic, grounded in the Description Logic $\mathcal{EL}^{++}$ introduced by [Baader, Brandt, and Lutz (IJCAI 2005)](https://www.ijcai.org/Proceedings/05/Papers/0372.pdf)) targets **polynomial-time TBox classification** of large class hierarchies, such as clinical ontologies (SNOMED CT, Gene Ontology) or deep systems-engineering taxonomies containing hundreds of thousands of classes.

Consider a standalone TBox with **zero instance triples** modeling how an ABL1 kinase domain contained in a BCR-ABL1 protein complex (`bio:partOf`) inherits that complex's cellular location (`bio:locatedIn`) to become a myeloid target:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Property chain: partOf followed by locatedIn implies locatedIn
bio:locatedIn owl:propertyChainAxiom ( bio:partOf bio:locatedIn ) .

# TBox existential definitions (no ABox individuals required)
bio:Abl1KinaseDomain rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty bio:partOf ;
    owl:someValuesFrom bio:BcrAblComplex
] .

bio:BcrAblComplex rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty bio:locatedIn ;
    owl:someValuesFrom bio:MyeloidCell
] .

bio:MyeloidTarget owl:equivalentClass [
    a owl:Restriction ;
    owl:onProperty bio:locatedIn ;
    owl:someValuesFrom bio:MyeloidCell
] .
```

An OWL 2 EL classifier executes **Horn completion rules** (deterministic `if-then` inference rules with no `OR` branching on the right-hand side), pioneered at scale by [ELK (Kazakov, Krötzsch, and Simančík, 2014)](https://doi.org/10.1007/s10817-013-9296-3). Core completion rules compose subsumptions, existential links, and property chains directly over normalized class expressions:

$$
\frac{C \sqsubseteq D \qquad D \sqsubseteq E}{C \sqsubseteq E}
\qquad\qquad
\frac{C \sqsubseteq \exists R.D \qquad D \sqsubseteq \exists S.E \qquad R \circ S \sqsubseteq T}{C \sqsubseteq \exists T.E}
$$

Applying the existential chain rule above proves $\text{Abl1KinaseDomain} \sqsubseteq \exists \text{locatedIn}.\text{MyeloidCell}$, and subsumption chaining against the equivalence definition proves `bio:Abl1KinaseDomain rdfs:subClassOf bio:MyeloidTarget` purely at the schema level, without a single instance of `bio:Abl1KinaseDomain` existing in the graph.

To keep classification polynomial, OWL 2 EL omits disjunction ($A \sqcup B$), complements ($\neg A$), universal restrictions ($\forall P.C$), inverse properties ($P^-$), and cardinality maxima (${\le}\,n\,P.C$).

Removing disjunction and negation eliminates case-splitting; removing inverses and universals prevents backward propagation across existential links. Every remaining inference fires monotonically over a polynomial set of class pairs in $\text{PTIME}$ combined complexity.

Choose OWL 2 EL when classifying large, deeply nested taxonomies driven by intersections, existential restrictions, and part-whole property chains.

### OWL 2 QL

**OWL 2 QL** (Query Language, grounded in $\text{DL-Lite}_{\mathcal{R}}$) supports **query rewriting over large ABoxes** without materialization. Writes stay fast and storage holds only asserted triples, while queries receive complete answers under the TBox.

Suppose a lightweight pharmacology TBox declares that every `bio:Drug` has at least one `bio:registryRef` belonging to a `bio:RegistryRecord` (a right-hand existential restriction, $\text{Drug} \sqsubseteq \exists \text{registryRef}.\text{RegistryRecord}$), and declares `bio:affectedBy` as the inverse of target links ($\text{affectedBy} \equiv \text{affects}^-$):

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

bio:Drug rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty bio:registryRef ;
    owl:someValuesFrom bio:RegistryRecord
] .

bio:affectedBy owl:inverseOf bio:affects .
```

When a caller asks which targets `bio:imatinib` affects via the inverse predicate (`SELECT ?x WHERE { ?x bio:affectedBy bio:imatinib }`), an OWL 2 QL reasoner does not materialize inverse edges across the store. It rewrites the query at execution time into a **finite union of conjunctive queries (UCQ)** over asserted triples:

```sparql
PREFIX bio: <https://bio.example/>

SELECT ?x WHERE {
  { ?x bio:affectedBy bio:imatinib }
  UNION
  { bio:imatinib bio:affects ?x }
}
```

Similarly, an existential test (`ASK { bio:asciminib bio:registryRef ?r }`) rewrites to match either an explicit `bio:registryRef` triple or `bio:asciminib a bio:Drug`, answering `true` even if the registry reference triple was omitted, because the TBox guarantees a registry record exists.

To guarantee finite rewrites, OWL 2 QL omits `owl:TransitiveProperty`, property chains, `owl:sameAs`, functional properties, and left-hand intersections ($A \sqcap B \sqsubseteq C$).

Transitive properties and recursive property chains can require unbounded traversal, which cannot be unfolded into a *finite* union of conjunctive queries. Fixed, acyclic property chains admit finite conjunctive rewrites, though OWL 2 QL excludes property chains along with transitivity to keep rewriting in $\text{AC}^0$ data complexity, allowing direct translation into non-recursive first-order queries such as plain SPARQL unions or SQL queries.

Choose OWL 2 QL when instance data is huge or mutates constantly, materialization is undesirable, and the ontology stays within hierarchies, inverses, disjointness, and right-hand existentials.

> **Check your intuition:** Why can OWL 2 QL rewrite `owl:inverseOf` into a finite SPARQL union over asserted triples, yet exclude `owl:TransitiveProperty`?

<details>
<summary>Reveal answer</summary>

An inverse property unfolds in one fixed step (`{ ?x q ?y } UNION { ?y p ?x }`), keeping the rewritten query finite and in $\text{AC}^0$ data complexity. Transitivity spans unbounded hop counts that cannot be expanded into any finite non-recursive union of conjunctive queries.

</details>

### OWL 2 RL

**OWL 2 RL** (Rule Language) supports **forward-chaining rule execution over instance graphs** where curated and extracted facts drive entailment.

W3C standardizes the OWL 2 RL/RDF ruleset, a partial axiomatization of the OWL 2 RDF-Based Semantics expressed as first-order Datalog rules. Those rules cover `owl:sameAs`, transitivity, inverses, symmetry, property chains, functional properties, existential restrictions on the left-hand side of subclass axioms, and disjointness contradiction checks.

Applying OWL 2 RL to `bio-kb.trig` (default graph plus `bio:literature-feed`) and the pharmacology ontology from [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) derives `bio:asciminib a bio:OncologyCandidate` in six deterministic rule applications, linking the drug to `bio:stat5-pathway` through the anonymous existential restriction and class intersection:

```mermaid
flowchart TD
    a1["bio:asciminib<br/>bio:affects<br/>bio:abl1-fusion"] --> s1["[eq-rep-o]<br/>asciminib<br/>affects bcr-abl"]
    a2["bio:abl1-fusion<br/>owl:sameAs<br/>bio:bcr-abl"] --> s1
    s1 --> s2["[prp-trp]<br/>asciminib<br/>affects stat5-pathway"]
    a3["bio:bcr-abl<br/>bio:affects<br/>bio:stat5-pathway"] --> s2
    t1["bio:affects a<br/>TransitiveProperty"] --> s2
    a4["bio:stat5-pathway<br/>a bio:OncogenicPathway"] --> s3["[cax-sco]<br/>stat5-pathway a<br/>ClinicalPathway"]
    a5["bio:OncogenicPathway<br/>rdfs:subClassOf<br/>bio:ClinicalPathway"] --> s3
    s2 --> s4["[cls-svf1]<br/>asciminib<br/>a _:r1"]
    s3 --> s4
    t2["_:r1: ∃affects.<br/>ClinicalPathway"] --> s4
    s4 --> s5["[cls-int1]<br/>asciminib<br/>a _:c1"]
    a6["bio:asciminib<br/>a bio:Drug"] --> s5
    t3["_:c1: Drug ⊓ _:r1"] --> s5
    s5 --> s6["[cax-sco]<br/>asciminib a<br/>OncologyCandidate"]
    t4["_:c1 rdfs:subClassOf<br/>OncologyCandidate"] --> s6
```

Once those rules close over the dataset, a single triple pattern returns three IRIs (`bio:asciminib`, `bio:imatinib`, and `bio:pimozide`).

Without additional inequality axioms, OWL leaves whether any two of those three drug IRIs denote distinct compounds open:

```sparql
PREFIX bio: <https://bio.example/>

SELECT ?drug WHERE {
  ?drug a bio:OncologyCandidate .
}
ORDER BY ?drug
```

If a stale curation import later asserts `bio:asciminib a bio:NonOncologyAgent`, OWL 2 RL's disjointness rule (`cax-dw`) fires immediately and flags a contradiction against `bio:OncologyCandidate`.

To guarantee termination in forward chaining, OWL 2 RL forbids **right-hand existential restrictions** ($\text{Drug} \sqsubseteq \exists \text{registryRef}.\text{RegistryRecord}$) and **right-hand disjunctions** ($A \sqsubseteq B \sqcup C$).

Forward chaining materializes concrete triples, so without an existing witness a right-hand existential can cause naïve forward chaining to mint a fresh blank node for an anonymous registry record. Although a finite model can satisfy cyclic existential rules when existing individuals already witness both restrictions, naïve forward chaining can generate unbounded fresh witnesses and loses any general termination guarantee for rule-based materialization in OWL 2 RL.

Forbidding right-hand existentials and disjunctions guarantees a finite fixpoint in $\text{PTIME}$ data complexity. That is why [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) writes $\text{Drug} \sqcap \exists \text{affects}.\text{ClinicalPathway} \sqsubseteq \text{OncologyCandidate}$ as a one-way `rdfs:subClassOf` axiom instead of `owl:equivalentClass`, which would add a forbidden right-hand existential in reverse.

Choose OWL 2 RL for pharmacology knowledge graphs, entity resolution with `owl:sameAs`, transitive pathway chains, and rule-based classification checks over instance data.

> **Check your intuition:** Why does OWL 2 RL forbid right-hand existential restrictions such as stating that every drug has some registry record?

<details>
<summary>Reveal answer</summary>

Forward chaining materializes concrete triples in the ABox. Even though a finite model can exist when existing individuals already satisfy the restrictions, naïve forward chaining over right-hand existentials can generate unbounded fresh witnesses, preventing a general termination guarantee in a finite $\text{PTIME}$ Datalog fixpoint.

</details>

### OWL 2 DL

**OWL 2 DL** implements the decidable Description Logic [$\mathcal{SROIQ}(\mathcal{D})$](https://www.cs.ox.ac.uk/ian.horrocks/Publications/download/2006/HoKS06a.pdf) (Horrocks, Kutz, and Sattler, 2006). It allows arbitrary combinations of disjunctions ($A \sqcup B$), complements ($\neg A$), universal restrictions ($\forall P.C$), qualified cardinalities (${\ge}\,n\,P.C$, ${\le}\,n\,P.C$), nominals, inverses, and property chains, subject to the chain-regularity and simple-role rules from [Logic foundations](logic-foundations.md#soundness-completeness-and-decidability).

Consider a clinical prioritization rule that none of the three tractable profiles can express completely. Every molecular target is either a validated or an exploratory target (both cataloged), and a prioritized candidate must affect only validated targets while carrying support from at least two distinct clinical trials via a separate simple property `bio:supportedByTrial` (because `bio:affects` is transitive):

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

# Covering axiom using disjunction: every target is validated or exploratory
bio:Target rdfs:subClassOf [
    a owl:Class ;
    owl:unionOf ( bio:ValidatedTarget bio:ExploratoryTarget )
] .
bio:ValidatedTarget owl:disjointWith bio:ExploratoryTarget .
bio:ValidatedTarget   rdfs:subClassOf bio:CatalogedTarget .
bio:ExploratoryTarget rdfs:subClassOf bio:CatalogedTarget .

# Universal restriction + qualified cardinality on a simple property
bio:PrioritizedCandidate owl:equivalentClass [
    a owl:Class ;
    owl:intersectionOf (
        bio:Drug
        [ a owl:Restriction ;
          owl:onProperty bio:affects ;
          owl:allValuesFrom bio:ValidatedTarget ]
        [ a owl:Restriction ;
          owl:onProperty bio:supportedByTrial ;
          owl:minQualifiedCardinality "2"^^xsd:nonNegativeInteger ;
          owl:onClass bio:ClinicalTrial ]
    )
] .
```

Different axioms drive distinct DL inferences here. Proving $\text{Target} \sqsubseteq \text{CatalogedTarget}$ forces **case-splitting over the covering union** ($\text{ValidatedTarget} \sqcup \text{ExploratoryTarget}$) to verify that both branches entail `bio:CatalogedTarget`, and deducing that any non-exploratory target must belong to `bio:ValidatedTarget` relies on that same disjunction.

Separately, proving that a class combining `bio:PrioritizedCandidate` with a target edge to `bio:ExploratoryTarget` is **unsatisfiable** ($\equiv \bot$) applies universal propagation ($\forall \text{affects}.\text{ValidatedTarget}$) together with `owl:disjointWith`.

A DL classifier also catches numerical contradictions, such as a class requiring both ${\ge}\,2$ and ${\le}\,1$ trials in `bio:ClinicalTrial`.

Deciding consistency, class satisfiability, and class subsumption in full OWL 2 DL is $\text{N2ExpTime}$-complete in combined complexity and relies on **tableaux** (model-building search with branching and backtracking), hypertableaux, or disjunctive consequence-based search. Production workloads bound DL runs with explicit time, work, or memory budgets.

Choose OWL 2 DL when an ontology relies on covering unions, negation, universal restrictions, or qualified cardinality counting, especially for TBox design auditing and clinical or formal domain modeling.

## Profile comparison

Each profile restricts expressivity to preserve its complexity bound and algorithmic strategy:

| Profile | Core algorithm | Complexity | Excluded constructs |
|---|---|---|---|
| RDFS | Forward Datalog rules. | $\text{PTIME}$ data | Transitivity, inverses, equality, disjointness, restrictions. |
| OWL 2 EL | Horn completion rules. | $\text{PTIME}$ combined | Disjunction, negation, universals, inverses, max cardinality. |
| OWL 2 QL | Query rewriting (UCQ). | $\text{AC}^0$ data | Transitivity, property chains, equality, left-hand conjunction. |
| OWL 2 RL | Forward Datalog rules. | $\text{PTIME}$ data | Right-hand existentials, right-hand disjunction. |
| OWL 2 DL | Tableaux or disjunctive saturation. | $\text{N2ExpTime}$ combined | Simple-role and regularity rules; needs budgets on hard inputs. |

## Reasoner optimizations

Although core OWL 2 DL decision problems (consistency, satisfiability, and subsumption) are $\text{N2ExpTime}$-complete in the worst case, reasoners such as **[ELK](https://doi.org/10.1007/s10817-013-9296-3)**, **[HermiT](https://doi.org/10.1007/s10817-014-9305-1)**, **[Konclude](https://doi.org/10.1016/j.websem.2014.06.003)**, and **Sparkles** classify ontologies with tens of thousands of classes in milliseconds or seconds.

Worst-case complexity measures adversarial inputs. Real engineering and biomedical ontologies are overwhelmingly Horn-shaped (intersections, existentials, and hierarchies) with sparse islands of disjunction or counting. Modern reasoners exploit that structure with several optimizations:

- **Tiered and hybrid classification (Konclude, Sparkles):** pair fast consequence-based saturation with fallback DL reasoning so Horn-shaped axioms finish without disjunctive branching.

  Konclude couples adapted saturation with tableau reasoning, while Sparkles selects the lowest consequence-based tier the axioms require (polynomial-time OWL 2 EL saturation, then Horn-$\mathcal{SHIQ}$ saturation, before invoking bounded disjunctive DL rules on non-Horn axioms).
- **General Concept Inclusion (GCI) absorption:** rewrite general axioms ($C \sqsubseteq D$, where the left-hand side $C$ is a complex class expression instead of a simple named class) into definitions attached directly to named classes whenever possible. Without absorption, every GCI behaves like a global disjunction ($\neg C \sqcup D$) that forces a tableaux reasoner to branch on every single node in the model.
- **Hypertableaux and anywhere blocking (HermiT, Konclude):** hypertableaux replace blind binary disjunction splitting with hyperresolution rules that prune redundant branches, while anywhere blocking stops existential node expansion as soon as an identical label pattern appears anywhere in the candidate model.
- **Locality-based module extraction:** before running expensive checks for a target class or query, extract a compact syntactic locality module of axioms that preserves every OWL 2 DL entailment over that signature ([Ontology alignment](ontology-alignment.md#syntactic-locality-module-extraction)), discarding unrelated parts of a huge ontology.
- **Told-subsumer and known-non-subsumption pruning:** classifying $n$ classes naively tests $O(n^2)$ pairs. Reasoners harvest asserted superclasses and cache counter-models found during satisfiability checks to eliminate almost all pairwise tests before invoking search.
- **Parallel saturation (ELK, Konclude, Sparkles):** consequence-based EL and Horn saturation partitions class contexts across CPU cores so independent subsumption derivations run concurrently.
- **Incremental maintenance:** tracking axiom dependencies lets small ontology or ABox edits update only affected contexts or derived triples instead of reclassifying the entire graph from scratch.

## Remaining complexity limits

These optimizations handle most domain ontologies, though two bottlenecks remain inherent to Description Logic:

- **Dense non-Horn combinations:** deeply nested disjunctions, large cardinality bounds (such as ${\ge}\,50$ distinct fillers), or cyclic mixes of inverses, nominals, and universals still trigger exponential branching. Bounded DL modes protect availability with time, work, width, or memory caps and report completeness flags on every run.
- **Full DL realization over massive ABoxes:** running full tableaux consistency and instance realization over tens of millions of triples can exceed practical memory and latency limits.

That boundary explains the standard multi-layer architecture in production knowledge graphs: run **OWL 2 EL or DL** to classify and audit the TBox, run **OWL 2 RL, QL, or RDFS** over large operational ABoxes, and run **SHACL or ShEx** to enforce closed-world data contracts.

## Materialization vs. query-time reasoning

Reasoners execute rules at write time or at query time, trading write cost against read latency:

- **Materialization (forward chaining):** computes all entailed triples ahead of time and stores them in a dedicated inferred graph. Subsequent SPARQL queries read asserted and derived triples at native index speed, while data writes or ontology changes require refreshing or incrementally maintaining the closure.
- **Query-time reasoning (rewriting or demand derivation):** stores no inferred triples. Each request either rewrites patterns into a union over asserted data (OWL 2 QL) or evaluates only the rule chains reachable from the query's bound terms (demand derivation). Writes stay cheap and per-caller access-control views work automatically, while complex queries pay derivation work per request.

Materialization fits read-heavy catalogs, dashboards, and pipelines that validate inferred types with SHACL. Query-time execution fits high-write datasets, exploratory queries, and security-partitioned views where different callers observe different subsets of the premises.

## Proofs and justifications

Automated inference without explanations turns a knowledge graph into an opaque black box. Derivation trees, Why-not traces, and minimal justifications make reasoning auditable.

### Derivation trees and Why-not explanations

A **derivation tree** traces an inferred triple step by step back to the exact rules and asserted named graphs that produced it:

```text
derivation 1 of 1 (depth 5):
  bio:asciminib a bio:OncologyCandidate              [cax-sco]
    _:c1 rdfs:subClassOf bio:OncologyCandidate       (TBox)
    bio:asciminib a _:c1                             [cls-int1]
      _:c1 owl:intersectionOf ( bio:Drug _:r1 )      (TBox)
      bio:asciminib a bio:Drug                       (default)
      bio:asciminib a _:r1                           [cls-svf1]
        _:r1 owl:onProperty bio:affects              (TBox)
        _:r1 owl:someValuesFrom bio:ClinicalPathway  (TBox)
        bio:stat5-pathway a bio:ClinicalPathway      [cax-sco]
          bio:OncogenicPathway rdfs:subClassOf bio:ClinicalPathway (TBox)
          bio:stat5-pathway a bio:OncogenicPathway   (default)
        bio:asciminib bio:affects bio:stat5-pathway  [prp-trp]
          bio:affects a owl:TransitiveProperty       (TBox)
          bio:asciminib bio:affects bio:bcr-abl      [eq-rep-o]
            bio:abl1-fusion owl:sameAs bio:bcr-abl   (literature-feed)
            bio:asciminib bio:affects bio:abl1-fusion (default)
          bio:bcr-abl bio:affects bio:stat5-pathway  (default)
```

Retracting `bio:literature-feed` removes the `owl:sameAs` premise and invalidates the proof. Conversely, a **Why-not** diagnosis reports which candidate rules matched partially and which exact missing premise prevented an expected triple from deriving.

### Minimal justifications for contradictions

When a TBox contains an unsatisfiable class or an ABox triggers a contradiction (such as asserting `bio:asciminib a bio:NonOncologyAgent`), scanning thousands of ontology axioms by hand is impractical.

A **minimal justification** isolates an inclusion-minimal subset of asserted axioms that still entails the contradiction (removing any single axiom breaks the entailment, though another justification with a different axiom count may exist), pinpointing the exact conflicting definitions so authors can repair the root cause.

On the running pharmacology platform, these pieces fit together in two layers: an OWL 2 EL or DL classifier audits the TBox schema for unsatisfiable classes before release, while OWL 2 RL closes `bio-kb.trig` and `bio:literature-feed` so `bio:OncologyCandidate` derivations and `bio:NonOncologyAgent` contradictions come with inspectable proofs.

## In Sparkles

Sparkles implements both rule-based ABox reasoning and native Rust TBox classification in one engine, with no JVM required:

- **Rule-based reasoning (RDFS, OWL 2 RL, OWL 2 QL, SWRL, Jena rules, Datalog):** supports forward materialization into `urn:x-sparkles:inferred` (or layered canonical-equality storage), query-time demand derivation, OWL 2 QL rewriting, derivation trees, Why-not diagnostics, and entailment diffs.

  Rule routers report outside-profile warnings and counts so callers can spot unsupported axioms. By default, reasoning reads only the default graph, so multi-graph examples configure named graphs such as `bio:literature-feed` explicitly in the reasoning inputs. See [Reasoning and rules](../features/reasoning-and-rules.md).
- **Tiered OWL 2 classification (`EL`, `Horn-SHIQ`, `DL`):** selects the lowest required consequence-based tier in native Rust (with bounded memory, work, and width caps and one-way fallbacks on overrun), caches kept taxonomies on disk, answers Manchester DL Queries, extracts locality modules, and isolates minimal unsatisfiability justifications. See [OWL 2 classification](../features/owl-classification.md).
- **Partial-run reporting:** a stopped partial classification run sets both `complete` and `completeForTaken` to false, whereas a finished run with excluded axioms reports `complete: false` and `completeForTaken: true`, so callers never mistake an incomplete stop or exclusion for proof of consistency or non-entailment.

In the browser UI, the Explore **Why is this inferred?** drawer traces rule-based derivations step by step on the graph:

![Explore graph and Why is this inferred drawer tracing Alice Ng through Manager and Employee to Person via two rdfs9 subclass steps](../images/explore-why.png)

The Ontology Workbench displays the classified inferred class tree beside asserted definitions so authors verify subsumptions directly:

![Ontology workbench displaying the asserted class tree beside the classified inferred hierarchy](../images/ontology-inferred.png)

Continue to [Validation with SHACL and ShEx](validation-and-shapes.md) to pair open-world inference with closed-world structural contracts that catch missing required properties and malformed writes.

---
description: Learn semantic reasoning from first principles, covering core reasoner tasks, Description Logic complexity, worked examples of RDFS and OWL 2 EL, QL, RL, and DL, modern reasoner optimizations, fundamental limits, and proofs.
---

# 5. Inference, profiles, and proofs

An ontology written in [Chapter 4](vocabularies-and-ontologies.md) sits inert as passive triples until a **reasoner** computes its logical consequences. Much as a static type checker deduces implicit types and catches impossible definitions before deployment, a deterministic reasoner derives every entailed fact under the chosen profile, flags contradictions, and outputs inspectable proof trees. By the end of this chapter, the operations TBox and `ops-catalog.trig` produce a four-step proof that `ops:refund-worker` requires human approval while explaining why each OWL 2 profile exists.

## Core reasoning tasks

Reasoning is not one monolithic operation. Description Logic systems separate five distinct computational tasks, each answering a different engineering question:

- **Consistency checking:** decides whether at least one mathematical interpretation satisfies every TBox and ABox axiom simultaneously. An inconsistent knowledge base entails every statement (logical explosion), so consistency must hold before trusting derived answers.
- **Satisfiability checking:** tests whether a named class *C* can contain at least one instance in some valid model. A class forced to be empty in every model is **unsatisfiable** (*C* ⊑ ⊥, equivalent to `owl:Nothing`), signaling a bug in the ontology axioms.
- **Classification (TBox entailment):** computes the complete inferred subsumption hierarchy (*C* ⊑ *D*) and equivalence classes (*C* ≡ *D*) across all named classes in the TBox, even when the ABox holds zero individuals.
- **Realization (ABox entailment):** computes the classes to which each concrete individual belongs and answers queries over asserted plus inferred triples.
- **Justification and proof extraction:** isolates the minimal set of asserted axioms or rule steps that entail a derived triple, explain an inconsistency, or diagnose why an expected triple failed to derive.

## Complexity of Description Logic

A natural first question is why the W3C did not ship one single reasoner algorithm for every OWL 2 ontology. The answer lies in computational complexity.

Complexity in knowledge representation is measured along two dimensions: **data complexity** fixes the TBox ontology and measures cost as the ABox grows to millions of triples, whereas **combined complexity** measures cost as both the TBox axioms and the ABox grow together.

Four algorithmic thresholds govern the Semantic Web stack:

- **AC⁰ data complexity (OWL 2 QL):** the reasoner compiles TBox axioms into a finite union of conjunctive queries at query time, without materializing triples. Evaluating that rewritten query takes a fixed number of non-recursive index lookups whose depth depends only on the TBox.
- **PTIME data complexity (RDFS and OWL 2 RL):** forward-chaining Datalog rules derive new triples strictly among individuals already named in the ABox. Because rules never invent new anonymous individuals, the total number of derivable triples is polynomially bounded by the ABox size and the fixpoint terminates in polynomial time.
- **PTIME combined complexity (OWL 2 EL):** completion rules propagate existential links and subsumptions deterministically across TBox classes without branching. Every rule fires monotonically over a polynomial set of class pairs.
- **N2ExpTime-complete combined complexity (full OWL 2 DL, `SROIQ(D)`):** full OWL 2 DL crosses into non-deterministic doubly exponential time because three expressive constructs interact combinatorially:
  1. **Disjunction (*A* ⊔ *B*) and negation force case-splitting:** when an individual belongs to *A* ⊔ *B*, a tableaux reasoner cannot tell which branch holds and must split search into separate candidate worlds, backtracking on contradictions. Stacking *k* independent disjunctions spawns up to 2^*k* branches.
  2. **Interacting existential (∃), universal (∀), and inverse (*P*⁻) chains create unbounded models:** if every service depends on a component whose inverse parent must depend on another service, tableaux search generates an infinite chain of anonymous nodes unless **blocking** rules detect repeating label patterns to terminate.
  3. **Qualified cardinality (≥ *n P*.*C*, ≤ *n P*.*C*) and nominals (`owl:oneOf`) add combinatorial counting:** enforcing exact counts of distinct individuals under No-UNA forces guessing which targets merge via `owl:sameAs` and which stay separate via `owl:differentFrom`.

Because `N2ExpTime` is intractable on arbitrary inputs, W3C standardized **three tractable OWL 2 profiles** (EL, QL, and RL) beside RDFS and full OWL 2 DL. Each profile deletes the exact constructs that trigger intractability for its target workload.

## The tractable profiles and full OWL 2 DL

Each profile below solves a distinct modeling problem, entails a concrete class of inferences, and deliberately excludes constructs to preserve its algorithmic guarantee.

### RDFS

RDFS provides lightweight vocabulary inheritance through `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, and `rdfs:range`.

On the operations dataset, asserting `ops:ledger-db a ops:PiiStore` alongside `ops:PiiStore rdfs:subClassOf ops:SensitiveStore` entails `ops:ledger-db a ops:SensitiveStore` in linear-to-polynomial time.

RDFS deliberately excludes transitivity, inverse properties, property chains, `owl:sameAs`, disjointness, and class restrictions. It can never connect `ops:refund-worker` across `ops:payments-gateway` to `ops:ledger-db`, nor can it detect any contradiction. Choose RDFS for self-describing vocabularies and basic class/property hierarchies where consistency checking and multi-hop rules are unneeded.

### OWL 2 EL

**OWL 2 EL** (Existential Logic, grounded in the DL `EL++`) is engineered for **polynomial-time TBox classification** of massive class hierarchies, such as clinical ontologies (SNOMED CT, Gene Ontology) or deep systems-engineering taxonomies containing hundreds of thousands of classes.

Consider a TBox with **zero instance triples** describing component containment and compliance zones:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Property chain: partOf followed by locatedIn implies locatedIn
ops:locatedIn owl:propertyChainAxiom ( ops:partOf ops:locatedIn ) .

# TBox existential definitions (no ABox individuals required)
ops:PaymentModule rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty ops:partOf ;
    owl:someValuesFrom ops:BillingCluster
] .

ops:BillingCluster rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty ops:locatedIn ;
    owl:someValuesFrom ops:PciZone
] .

ops:RegulatedComponent owl:equivalentClass [
    a owl:Restriction ;
    owl:onProperty ops:locatedIn ;
    owl:someValuesFrom ops:PciZone
] .
```

An OWL 2 EL classifier chains the two existential restrictions through the property chain and proves `ops:PaymentModule rdfs:subClassOf ops:RegulatedComponent` purely at the schema level, without a single instance of `ops:PaymentModule` existing in the graph.

To keep classification polynomial, OWL 2 EL omits disjunction (*A* ⊔ *B*), complements (¬*A*), universal restrictions (∀*P*.*C*), inverse properties, and cardinality maxima (≤ *n*). Removing disjunction and negation eliminates case-splitting; removing inverses and universals prevents backward propagation across existential links. Every remaining inference follows deterministic Horn completion rules in `PTIME` combined complexity.

Choose OWL 2 EL when classifying large, deeply nested taxonomies driven by intersections, existential restrictions, and part-whole property chains.

### OWL 2 QL

**OWL 2 QL** (Query Language, grounded in `DL-Lite_R`) is engineered for **query rewriting over large ABoxes** with zero materialization. Writes stay fast and storage holds only asserted triples, while queries receive complete answers under the TBox.

Suppose a lightweight operations TBox declares that every `ops:Service` has at least one `ops:owner` belonging to an `ops:Team` (a right-hand existential restriction), and declares `ops:dependedOnBy` as the inverse of dependency edges:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:Service rdfs:subClassOf [
    a owl:Restriction ;
    owl:onProperty ops:owner ;
    owl:someValuesFrom ops:Team
] .

ops:dependedOnBy owl:inverseOf ops:dependsOn .
```

When a caller asks which components `ops:checkout` depends on via the inverse predicate (`SELECT ?x WHERE { ?x ops:dependedOnBy ops:checkout }`), an OWL 2 QL reasoner does not materialize inverse edges across the store. It rewrites the query at execution time into a **finite union of conjunctive queries (UCQ)** over asserted triples:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?x WHERE {
  { ?x ops:dependedOnBy ops:checkout }
  UNION
  { ops:checkout ops:dependsOn ?x }
}
```

Similarly, an existential test (`ASK { ops:refund-worker ops:owner ?t }`) rewrites to match either an explicit `ops:owner` triple or `ops:refund-worker a ops:Service`, answering `true` even if the owner triple was omitted, because the TBox guarantees an owner exists.

To guarantee finite rewrites, OWL 2 QL omits `owl:TransitiveProperty`, property chains, `owl:sameAs`, functional properties, and left-hand intersections (*A* ⊓ *B* ⊑ *C*). Transitive properties and property chains require unbounded recursion, which cannot be unfolded into a *finite* union of conjunctive queries. Keeping rewrites finite preserves `AC⁰` data complexity, allowing direct translation into plain index scans or SQL joins.

Choose OWL 2 QL when instance data is huge or mutates constantly, materialization is undesirable, and the ontology stays within hierarchies, inverses, disjointness, and right-hand existentials.

### OWL 2 RL

**OWL 2 RL** (Rule Language) is engineered for **forward-chaining rule execution over instance graphs** where operational data drives entailment. Its semantics are defined directly as a standardized set of first-order Datalog rules (the OWL 2 RL/RDF ruleset) covering `owl:sameAs`, transitivity, inverses, symmetry, property chains, functional properties, existential restrictions on the left-hand side of subclass axioms, and disjointness contradiction checks.

Applying OWL 2 RL to `ops-catalog.trig` (default graph plus `ops:telemetry-feed`) and the operations ontology from [Chapter 4](vocabularies-and-ontologies.md) derives `ops:refund-worker a ops:RequiresHumanApproval` in four deterministic rule steps, even though zero asserted triples link the worker directly to `ops:ledger-db`:

```mermaid
flowchart TD
    a1["ops:refund-worker ops:dependsOn ops:payments-gateway"] --> s1["eq-rep-o: refund-worker dependsOn billing-api"]
    a2["ops:payments-gateway owl:sameAs ops:billing-api"] --> s1
    s1 --> s2["prp-trp: refund-worker dependsOn ledger-db"]
    a3["ops:billing-api ops:dependsOn ops:ledger-db"] --> s2
    a4["ops:ledger-db a ops:PiiStore"] --> s3["cax-sco: ledger-db a SensitiveStore"]
    a5["ops:PiiStore rdfs:subClassOf ops:SensitiveStore"] --> s3
    s2 --> s4["cls-svf1 + cax-sco: refund-worker a RequiresHumanApproval"]
    s3 --> s4
```

Once those rules close over the dataset, a single triple pattern finds all four approval-gated services (`ops:billing-api`, `ops:checkout`, `ops:payments-gateway`, and `ops:refund-worker`) without property paths or manual alias traversal:

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service WHERE {
  ?service a ops:RequiresHumanApproval .
}
ORDER BY ?service
```

If a stale automation script later asserts `ops:refund-worker a ops:AutoDeployEligible`, OWL 2 RL's disjointness rule (`cax-dw`) fires immediately and flags a contradiction against `ops:RequiresHumanApproval`.

To guarantee termination in forward chaining, OWL 2 RL forbids **right-hand existential restrictions** (*Service* ⊑ ∃*owner*.*Team*) and **right-hand disjunctions** (*A* ⊑ *B* ⊔ *C*). Forward chaining materializes concrete triples, so a right-hand existential forces the rule engine to invent fresh blank nodes ("there exists some anonymous team"). Whenever two existential rules form a cycle (every team has a lead who belongs to a team), forward chaining generates blank nodes forever without terminating. Forbidding right-hand existentials and disjunctions guarantees a finite fixpoint in `PTIME` data complexity.

Choose OWL 2 RL for operational knowledge graphs, entity resolution with `owl:sameAs`, transitive impact chains, and rule-based policy enforcement over instance data.

### OWL 2 DL

**OWL 2 DL** provides the full decidable expressivity of the Description Logic `SROIQ(D)`. It supports arbitrary combinations of disjunctions (*A* ⊔ *B*), complements (¬*A*), universal restrictions (∀*P*.*C*), qualified cardinality restrictions (≥ *n P*.*C*, ≤ *n P*.*C*), nominals, inverses, and property chains (subject to global regularity constraints that preserve decidability).

Consider a high-assurance deployment policy that none of the three tractable profiles can express completely:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

# Covering axiom using disjunction: every component is approved or legacy
ops:Component rdfs:subClassOf [
    a owl:Class ;
    owl:unionOf ( ops:ApprovedComponent ops:LegacyComponent )
] .
ops:ApprovedComponent owl:disjointWith ops:LegacyComponent .

# Universal restriction + qualified cardinality
ops:HardenedService owl:equivalentClass [
    a owl:Class ;
    owl:intersectionOf (
        ops:Service
        [ a owl:Restriction ;
          owl:onProperty ops:dependsOn ;
          owl:allValuesFrom ops:ApprovedComponent ]
        [ a owl:Restriction ;
          owl:onProperty ops:hasReplicaIn ;
          owl:minQualifiedCardinality "2"^^xsd:nonNegativeInteger ;
          owl:onClass ops:Region ]
    )
] .
```

Proving that a class requiring `ops:HardenedService` alongside a dependency on `ops:LegacyComponent` is **unsatisfiable** requires case-splitting over the union, applying universal propagation, and checking disjointness together. Likewise, deducing that any component proven not to be legacy must belong to `ops:ApprovedComponent` relies on the covering disjunction.

A DL classifier also catches numerical contradictions, such as a class requiring both at least two replicas and at most one replica in `ops:Region`.

Full OWL 2 DL reasoning is `N2ExpTime-complete` in the worst case and relies on tableaux, hypertableaux, or disjunctive consequence-based search. Production workloads bound DL runs with explicit time, step, and memory budgets.

Choose OWL 2 DL when an ontology genuinely relies on covering unions, negation, universal restrictions, or qualified cardinality counting, especially for TBox design auditing and clinical or formal domain modeling.

## Profile comparison

The five levels trade expressivity against algorithmic guarantees along a clear spectrum:

| Profile | Core strength | Complexity | Key exclusions |
|---|---|---|---|
| RDFS | Basic class and property inheritance. | PTIME data | Transitivity, inverses, equality, disjointness, restrictions. |
| OWL 2 EL | Classifying huge existential TBoxes. | PTIME combined | Disjunction, negation, universals, inverses, max cardinality. |
| OWL 2 QL | Query rewriting with zero materialization. | AC⁰ data | Transitivity, property chains, equality, left-hand conjunction. |
| OWL 2 RL | Forward-chaining rules over instance graphs. | PTIME data | Right-hand existentials, right-hand disjunction. |
| OWL 2 DL | Full decidable `SROIQ(D)` modeling. | N2ExpTime combined | None within DL; requires budgets on hard inputs. |

## Beating worst-case complexity in practical reasoners

If full OWL 2 DL is `N2ExpTime-complete`, it is reasonable to ask how real reasoners such as **ELK**, **HermiT**, **Konclude**, and **Sparkles** classify ontologies with tens of thousands of classes in milliseconds or seconds.

Worst-case complexity measures adversarial inputs. Real engineering and biomedical ontologies are overwhelmingly Horn-shaped (intersections, existentials, and hierarchies) with sparse islands of disjunction or counting. Modern reasoners exploit that structure through seven algorithmic techniques:

- **Tiered and hybrid classification (Konclude, Sparkles):** run polynomial OWL 2 EL and Horn-SHIQ saturation first to settle roughly 95 to 99% of class subsumptions, reserving expensive tableaux or hypertableaux search strictly for the small non-Horn residue.
- **General Concept Inclusion (GCI) absorption:** rewrite general axioms (*C* ⊑ *D*) into definitions attached directly to named classes whenever possible. Without absorption, every GCI acts as a global disjunction (¬*C* ⊔ *D*) that forces a tableaux reasoner to branch on every single node in the model.
- **Hypertableaux and anywhere blocking (HermiT, Konclude):** hypertableaux replace blind binary disjunction splitting with hyperresolution rules that prune redundant branches, while anywhere blocking stops existential node expansion as soon as an identical label pattern appears anywhere in the candidate model.
- **Locality-based module extraction:** before running expensive checks for a target class or query, extract the minimal syntactic locality module of axioms that preserves every OWL 2 DL entailment over that signature, discarding unrelated parts of a huge ontology.
- **Told-subsumer and known-non-subsumption pruning:** classifying *n* classes naively tests *O*(*n*²) pairs. Reasoners harvest asserted superclasses and cache counter-models found during satisfiability checks to eliminate almost all pairwise tests before invoking search.
- **Parallel saturation (ELK, Konclude, Sparkles):** consequence-based EL and Horn saturation partitions class contexts across CPU cores so independent subsumption derivations run concurrently.
- **Incremental maintenance:** tracking axiom dependencies lets small ontology or ABox edits update only affected contexts or derived triples instead of reclassifying the entire graph from scratch.

## Fundamental limits beyond optimization

Optimizations bridge the gap for typical domain ontologies, yet two hard boundaries remain inherent to Description Logic:

- **Dense non-Horn combinations:** ontologies containing deeply nested disjunctions, large numerical cardinality bounds (such as `≥ 50` distinct fillers), or cyclic combinations of inverses, nominals, and universal restrictions still trigger exponential branching and state explosion. Production deployments protect availability by enforcing strict step, time, and memory budgets and checking completeness flags on every run.
- **Full DL realization over massive ABoxes:** running full tableaux consistency and instance realization over tens of millions of instance triples exhausts memory and latency budgets on any engine. That mathematical boundary explains the standard multi-layer architecture used in production knowledge graphs: apply **OWL 2 EL or DL** to classify and audit the TBox, apply **OWL 2 RL, QL, or RDFS** to reason over large operational ABoxes, and apply **SHACL or ShEx** to validate closed-world data contracts.

## Materialization versus query-time execution

Reasoners execute rules at two different points in the data lifecycle, trading write cost against read latency:

- **Materialization (forward chaining):** computes all entailed triples ahead of time and stores them in a dedicated inferred graph. Subsequent SPARQL queries read asserted and derived triples at native index speed, while data writes or ontology changes require refreshing or incrementally maintaining the closure.
- **Query-time reasoning (rewriting or demand derivation):** stores zero inferred triples. Each request either rewrites patterns into a union over asserted data (OWL 2 QL) or evaluates only the rule chains reachable from the query's bound terms (demand derivation). Writes stay cheap and per-caller access-control views work automatically, while complex queries pay derivation work per request.

Materialization fits read-heavy catalogs, dashboards, and pipelines that validate inferred types with SHACL. Query-time execution fits high-write datasets, exploratory queries, and security-partitioned views where different callers observe different subsets of the premises.

## Proofs, diagnostics, and justifications

Automated inference without explanations turns a knowledge graph into an opaque black box. Three diagnostic artifacts keep reasoning auditable:

### Derivation trees and Why-not explanations

A **derivation tree** traces an inferred triple step by step back to the exact rules and asserted named graphs that produced it:

```text
derivation 1 of 1 (depth 4):
  ops:refund-worker a ops:RequiresHumanApproval         [cax-sco]
    ops:refund-worker a _:r1                            [cls-svf1]
      ops:ledger-db a ops:SensitiveStore                [cax-sco]
        ops:ledger-db a ops:PiiStore                    (asserted in default)
      ops:refund-worker ops:dependsOn ops:ledger-db     [prp-trp]
        ops:refund-worker ops:dependsOn ops:billing-api [eq-rep-o]
          ops:payments-gateway owl:sameAs ops:billing-api (asserted in ops:telemetry-feed)
          ops:refund-worker ops:dependsOn ops:payments-gateway (asserted in default)
        ops:billing-api ops:dependsOn ops:ledger-db     (asserted in default)
```

Retracting `ops:telemetry-feed` removes the `owl:sameAs` premise and invalidates the proof cleanly. Conversely, a **Why-not** diagnosis reports which candidate rules matched partially and which exact missing premise prevented an expected triple from deriving.

### Minimal justifications for contradictions

When a TBox contains an unsatisfiable class or an ABox triggers a contradiction (such as asserting `ops:refund-worker a ops:AutoDeployEligible`), scanning thousands of ontology axioms by hand is impractical. A **minimal justification** isolates the smallest subset of axioms that still entails the contradiction, pinpointing the exact conflicting definitions so authors can repair the root cause.

On the running operations platform, these pieces fit together in two layers: an OWL 2 EL or DL classifier audits the TBox schema for unsatisfiable classes before release, while OWL 2 RL closes the catalog and `ops:telemetry-feed` ABox so `ops:RequiresHumanApproval` derivations and `ops:AutoDeployEligible` contradictions come with inspectable proofs.

## Optional intuition check

Pause on two profile design boundaries before moving to validation.

### Transitivity inside OWL 2 QL

Why can OWL 2 QL rewrite `owl:inverseOf` into a finite SPARQL union over asserted triples, yet deliberately excludes `owl:TransitiveProperty`?

An inverse property unfolds in one fixed step (`{ ?x q ?y } UNION { ?y p ?x }`), keeping the rewritten query finite and in `AC⁰` data complexity. Transitivity spans unbounded hop counts that cannot be expanded into any finite non-recursive union of conjunctive queries.

### Right-hand existentials inside OWL 2 RL

Why does OWL 2 RL forbid right-hand existential restrictions such as stating that every service has some owner team?

Forward chaining materializes concrete triples in the ABox. Materializing a right-hand existential forces the engine to mint a fresh blank node, and cyclic rules would mint new blank nodes forever instead of terminating in a finite `PTIME` Datalog fixpoint.

## In Sparkles

Sparkles implements both rule-based ABox reasoning and native Rust TBox classification in one engine, with no JVM required:

- **Rule-based reasoning (`RDFS`, `OWL 2 RL`, `OWL 2 QL`, SWRL, Jena rules, Datalog):** supports forward materialization into `urn:x-sparkles:inferred` (or layered canonical-equality storage), query-time demand derivation, OWL 2 QL rewriting, derivation trees, Why-not diagnostics, and entailment diffs. See [Reasoning and rules](../features/reasoning-and-rules.md).
- **Tiered OWL 2 classification (`EL`, `Horn-SHIQ`, `DL`):** classifies ontologies in native Rust, caches kept taxonomies on disk, answers Manchester DL Queries, extracts locality modules, and isolates minimal unsatisfiability justifications. See [OWL 2 classification](../features/owl-classification.md).

Continue to [Chapter 6: Validation with SHACL and ShEx](validation-and-shapes.md) to pair open-world inference with closed-world structural contracts that catch missing runbooks and malformed writes.

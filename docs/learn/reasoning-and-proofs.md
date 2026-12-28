---
description: Learn semantic reasoning from first principles, covering logic foundations, core reasoner tasks, Description Logic complexity, worked examples of RDFS and OWL 2 EL, QL, RL, and DL, modern reasoner optimizations, fundamental limits, and proofs.
---

# 5. Inference, profiles, and proofs

An ontology written in [Chapter 4](vocabularies-and-ontologies.md) sits inert as passive triples until a **reasoner** computes its logical consequences. Much as a static type checker deduces implicit types and catches impossible definitions before deployment, a deterministic reasoner derives every entailed fact under the chosen profile, flags contradictions, and outputs inspectable proof trees.

Choosing a reasoner also involves an algorithmic tradeoff between expressive power and computational cost, which is why W3C standardized three tractable [OWL 2 profiles](https://www.w3.org/TR/owl2-profiles/) (EL, QL, and RL) beside RDFS and full OWL 2 DL, summarized in the [OWL 2 Overview](https://www.w3.org/TR/owl2-overview/). By the end of this chapter, each profile runs on a concrete modeling problem, and combining the operations TBox from [Chapter 4](vocabularies-and-ontologies.md) with `ops-catalog.trig` and `ops:telemetry-feed` from [Chapter 1](rdf-graphs.md) produces a five-rule proof that `ops:refund-worker` requires human approval.

## Logic foundations

Formal logic defines what a reasoner is allowed to conclude, why open-world ontologies differ from closed-world checks, and why expressive profiles hit computational limits.

### Syntax, interpretations, and models

An ontology or RDF graph begins as **syntax**: finite strings of axioms and triples stored in a knowledge base *K*. Symbols such as `ops:PiiStore`, `ops:dependsOn`, and `ops:ledger-db` carry no built-in meaning as raw text.

**Semantics** assigns meaning to those symbols through a mathematical **interpretation** *I* = (Δᴵ, ·ᴵ). In Description Logic and OWL 2 Direct Semantics, Δᴵ is a **non-empty** domain of individual elements (kept disjoint from a separate datatype domain for literals), and the mapping function ·ᴵ assigns:

- a subset *C*ᴵ ⊆ Δᴵ to each named class *C* (with `owl:Thing`ᴵ = Δᴵ and `owl:Nothing`ᴵ = ∅);
- a binary relation *P*ᴵ ⊆ Δᴵ × Δᴵ to each object property *P* (and a relation from Δᴵ into the datatype domain to each datatype property);
- an element *a*ᴵ ∈ Δᴵ to each named individual *a* (under No-UNA, distinct IRIs may map to the same element).

RDF 1.2 Semantics follows the same structure over a non-empty universe of resources, mapping IRIs to resources and properties to binary relation extensions.

An interpretation *I* **satisfies** an axiom α (written *I* ⊨ α) when its sets and relations obey the axiom's condition: *C* ⊑ *D* holds when *C*ᴵ ⊆ *D*ᴵ, a type assertion `a rdf:type C` holds when *a*ᴵ ∈ *C*ᴵ, and a property assertion `a P b` holds when (*a*ᴵ, *b*ᴵ) ∈ *P*ᴵ. An interpretation that satisfies every axiom in *K* is a **model** of *K* (*I* ⊨ *K*).

Consider a minimal knowledge base *K* containing two statements: `ops:PiiStore rdfs:subClassOf ops:SensitiveStore` and `ops:ledger-db a ops:PiiStore`. One model *I*₁ maps the ledger database to *d*₁ with *PiiStore*ᴵ¹ = {*d*₁} and *SensitiveStore*ᴵ¹ = {*d*₁}. A second model *I*₂ keeps those assignments while extending the domain with an extra element *d*₂ in *SensitiveStore*ᴵ² = {*d*₁, *d*₂}. An interpretation *I*₃ with *ledger-db*ᴵ³ = *d*₁, *PiiStore*ᴵ³ = {*d*₁}, and *SensitiveStore*ᴵ³ = ∅ violates the subclass inclusion and is not a model of *K*.

![Two-panel diagram showing interpretations I1, I2, and I3 of K beside concentric interpretation sets illustrating entailment, monotonic model shrinking, and zero-model inconsistency](../images/learn-model-entailment.svg)

### Entailment vs. derivation

Model theory separates mathematical truth from mechanical computation:

- **Entailment (*K* ⊨ α):** *K* entails α when α holds in **every** model of *K* (every interpretation *I* with *I* ⊨ *K* also satisfies *I* ⊨ α). In the example above, every model of *K* satisfies *ledger-db*ᴵ ∈ *PiiStore*ᴵ ⊆ *SensitiveStore*ᴵ, so *K* ⊨ `ops:ledger-db a ops:SensitiveStore`.
- **Derivation (*K* ⊢ α):** a reasoner derives α from *K* when a finite sequence of inference rules or search steps produces α from the written axioms of *K*.

Entailment quantifies over all possible models (often infinitely many), while derivation executes a finite algorithm that emits an inspectable proof. That distinction explains the **Open-World Assumption (OWA)** directly. Because `ops-catalog.trig` omits any `ops:runbook` triple for `ops:refund-worker`, *K* admits models where that service has an outgoing runbook edge and models where it has none. Neither presence nor absence holds in every model, so *K* entails neither statement.

### Satisfiability, consistency, and explosion

Model existence defines two distinct health checks over an ontology:

- **Class satisfiability:** a class *C* is **satisfiable** under *K* when some model *I* of *K* has *C*ᴵ ≠ ∅. When *C*ᴵ = ∅ in every model of *K*, *C* is **unsatisfiable** (*C* ≡ ⊥, equivalent to `owl:Nothing`). An unsatisfiable class can coexist with an otherwise consistent ontology as long as no axiom forces an instance into *C* (absence of explicit named instances alone is not enough, because an axiom such as `⊤ ⊑ ∃R.C` forces an instance, possibly unnamed, into *C* and makes *K* inconsistent). Defining a class as a subclass of both disjoint classes `ops:AutoDeployEligible` and `ops:RequiresHumanApproval` makes that class unsatisfiable while leaving *K* consistent when no assertion or axiom forces an element into it.
- **Consistency and logical explosion:** a knowledge base *K* is **consistent** when it has at least one model and **inconsistent** when it has **zero** models (such as asserting `ops:refund-worker a ops:AutoDeployEligible` once it also belongs to `ops:RequiresHumanApproval`). Because entailment asks whether α holds in every model of *K*, an empty set of models makes *K* ⊨ α hold vacuously for **every** statement α. Logicians call this collapse **logical explosion** (*ex falso quodlibet*: from falsehood, anything follows).

### Monotonicity vs. non-monotonicity

An entailment relation is **monotonic** when adding axioms can never retract a previously valid entailment: if *K* ⊨ α and *K* ⊆ *K*′, then *K*′ ⊨ α. Every model of the larger set *K*′ also satisfies *K*, so adding axioms can only shrink the set of models (adding new entailments or reducing the model set to zero and causing inconsistency), never introduce a counter-model that falsifies α. Open-world RDFS and OWL 2 entailment are strictly monotonic, which allows teams to merge independent graphs without breaking prior proofs.

Closed-world checks are **non-monotonic**: adding a new triple can invalidate an earlier conclusion. In SHACL and ShEx, omitting `ops:runbook` on `ops:refund-worker` triggers a violation, and inserting that runbook triple flips the check from failing to passing.

SQL `NOT EXISTS`, SPARQL `FILTER NOT EXISTS`, and SPARQL `MINUS` are also non-monotonic (even though the two SPARQL operators differ semantically on disjoint variables, as [Chapter 3](sparql.md) explains): inserting a matching triple can remove a previously returned row.

### Soundness, completeness, and decidability

Three formal guarantees evaluate any reasoning algorithm against model-theoretic entailment:

- **Soundness (*K* ⊢ α ⇒ *K* ⊨ α):** every derived statement is genuinely entailed by *K*, guaranteeing zero false positives. Production reasoners treat soundness as mandatory.
- **Completeness (*K* ⊨ α ⇒ *K* ⊢ α):** every entailed statement is derived by the algorithm, guaranteeing zero missed answers. Profile-restricted rule engines (such as OWL 2 RL encountering an outside-profile right-hand existential) or bounded OWL 2 DL classifiers hitting a time, width, or memory cap preserve soundness while trading completeness for predictable latency. Rule routers surface outside-profile warnings and counts, while bounded classifiers report partial classification runs with `complete: false` (and `completeForTaken`) so callers know an incomplete run cannot certify non-entailment or consistency.
- **Decidability:** a decision problem is decidable when an algorithm terminates with a correct yes or no answer on every valid input in finite time. Unrestricted First-Order Logic is undecidable: valid entailments are semi-decidable (proof search eventually succeeds when *K* ⊨ α holds), whereas non-entailments can run forever. OWL 2 DL (`SROIQ(D)`) restricts full First-Order Logic to stay decidable by enforcing **regularity** on property chains (ordering properties so chains avoid cyclic non-regular recursion) and **simple-role restrictions** (requiring cardinality axioms, functional and inverse-functional object properties, self-restrictions, irreflexivity, asymmetry, and property disjointness to reference only simple properties, excluding transitive properties and the superproperties implied by property chains, even though a property appearing inside a chain's body can itself remain simple). By contrast, OWL 2 Full interprets arbitrary RDF graphs under RDF-Based Semantics without DL syntactic or global restrictions, making entailment undecidable.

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

- **AC⁰ data complexity (OWL 2 QL):** for a fixed query and TBox ontology, answering conjunctive queries lies in `AC⁰` (the class of problems solvable by constant-depth, polynomial-size Boolean circuits as the ABox grows). In database terms, the reasoner rewrites the query into a finite union of conjunctive queries (a non-recursive first-order, SQL, or SPARQL query) evaluated directly against asserted triples without materialization.
- **PTIME data complexity (RDFS and OWL 2 RL):** forward-chaining Datalog rules derive new triples strictly among individuals already named in the ABox. Because rules never invent new anonymous individuals, the total number of derivable triples is polynomially bounded by the ABox size and the fixpoint terminates in polynomial time.
- **PTIME combined complexity (OWL 2 EL):** completion rules propagate existential links and subsumptions deterministically across TBox classes without branching. Every rule fires monotonically over a polynomial set of class pairs.
- **N2ExpTime-complete combined complexity for core OWL 2 DL decision problems (`SROIQ(D)`):** deciding ontology consistency, class satisfiability, and class subsumption in full OWL 2 DL is complete for non-deterministic doubly exponential time because three expressive constructs interact combinatorially:
  1. **Disjunction (*A* ⊔ *B*) and negation force case-splitting:** when an individual belongs to *A* ⊔ *B*, a tableaux reasoner cannot tell which branch holds and must split search into separate candidate worlds, backtracking on contradictions. Stacking *k* independent disjunctions spawns up to 2^*k* branches.
  2. **Interacting existential (∃), universal (∀), and inverse (*P*⁻) chains create unbounded models:** if every service depends on a component whose inverse parent must depend on another service, tableaux search generates an infinite chain of anonymous nodes unless **blocking** rules detect repeating label patterns to terminate.
  3. **Qualified cardinality (≥ *n P*.*C*, ≤ *n P*.*C*) and nominals (`owl:oneOf`) add combinatorial counting:** enforcing exact counts of distinct individuals under No-UNA forces guessing which targets merge via `owl:sameAs` and which stay separate via `owl:differentFrom`.

Because `N2ExpTime` is intractable on arbitrary inputs, W3C standardized **three tractable OWL 2 profiles** (EL, QL, and RL) beside RDFS and full OWL 2 DL. Each profile deletes the exact constructs that trigger intractability for its target workload.

![Expressivity lattice showing RDFS branching into OWL 2 QL, RL, and EL before converging into OWL 2 DL below the decidability ceiling of OWL 2 Full](../images/learn-owl-complexity-lattice.svg)

## Tractable profiles and OWL 2 DL

Each profile below solves a distinct modeling problem, entails a concrete class of inferences, and deliberately excludes constructs to preserve its algorithmic guarantee.

### RDFS

RDFS provides lightweight vocabulary inheritance through `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, and `rdfs:range`.

On the operations dataset, asserting `ops:ledger-db a ops:PiiStore` alongside `ops:PiiStore rdfs:subClassOf ops:SensitiveStore` entails `ops:ledger-db a ops:SensitiveStore` in linear-to-polynomial time.

RDFS deliberately excludes transitivity, inverse properties, property chains, `owl:sameAs`, disjointness, and class restrictions. It can never connect `ops:refund-worker` across `ops:payments-gateway` to `ops:ledger-db`, and outside recognized datatype clashes under D-entailment it cannot detect logical contradictions. Choose RDFS for self-describing vocabularies and basic class/property hierarchies where ontological consistency checking and multi-hop rules are unneeded.

### OWL 2 EL

**OWL 2 EL** (Existential Logic, grounded in the DL `EL++`) is engineered for **polynomial-time TBox classification** of massive class hierarchies, such as clinical ontologies (SNOMED CT, Gene Ontology) or deep systems-engineering taxonomies containing hundreds of thousands of classes.

Consider a standalone TBox with **zero instance triples** modeling how a payment module contained in a billing cluster (`ops:partOf`) inherits that cluster's PCI compliance zone (`ops:locatedIn`) to become a regulated component:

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

To guarantee finite rewrites, OWL 2 QL omits `owl:TransitiveProperty`, property chains, `owl:sameAs`, functional properties, and left-hand intersections (*A* ⊓ *B* ⊑ *C*). Transitive properties and property chains require unbounded recursion, which cannot be unfolded into a *finite* union of conjunctive queries. Keeping rewrites finite preserves `AC⁰` data complexity, allowing direct translation into non-recursive first-order queries such as plain SPARQL unions or SQL queries.

Choose OWL 2 QL when instance data is huge or mutates constantly, materialization is undesirable, and the ontology stays within hierarchies, inverses, disjointness, and right-hand existentials.

> **Check your intuition:** Why can OWL 2 QL rewrite `owl:inverseOf` into a finite SPARQL union over asserted triples, yet deliberately excludes `owl:TransitiveProperty`?
>
> **Answer:** An inverse property unfolds in one fixed step (`{ ?x q ?y } UNION { ?y p ?x }`), keeping the rewritten query finite and in `AC⁰` data complexity. Transitivity spans unbounded hop counts that cannot be expanded into any finite non-recursive union of conjunctive queries.

### OWL 2 RL

**OWL 2 RL** (Rule Language) is engineered for **forward-chaining rule execution over instance graphs** where operational data drives entailment. Its semantics are defined directly as a standardized set of first-order Datalog rules (the OWL 2 RL/RDF ruleset) covering `owl:sameAs`, transitivity, inverses, symmetry, property chains, functional properties, existential restrictions on the left-hand side of subclass axioms, and disjointness contradiction checks.

Applying OWL 2 RL to `ops-catalog.trig` (default graph plus `ops:telemetry-feed`) and the operations ontology from [Chapter 4](vocabularies-and-ontologies.md) derives `ops:refund-worker a ops:RequiresHumanApproval` in five deterministic rule applications, linking the worker to `ops:ledger-db` through the blank-node restriction `_:r1`:

```mermaid
flowchart TD
    a1["ops:refund-worker<br/>ops:dependsOn<br/>ops:payments-gateway"] --> s1["[eq-rep-o]<br/>refund-worker<br/>dependsOn billing-api"]
    a2["ops:payments-gateway<br/>owl:sameAs<br/>ops:billing-api"] --> s1
    s1 --> s2["[prp-trp]<br/>refund-worker<br/>dependsOn ledger-db"]
    a3["ops:billing-api<br/>ops:dependsOn<br/>ops:ledger-db"] --> s2
    t1["ops:dependsOn a<br/>TransitiveProperty"] --> s2
    a4["ops:ledger-db<br/>a ops:PiiStore"] --> s3["[cax-sco]<br/>ledger-db a<br/>SensitiveStore"]
    a5["ops:PiiStore<br/>rdfs:subClassOf<br/>ops:SensitiveStore"] --> s3
    s2 --> s4["[cls-svf1]<br/>refund-worker<br/>a _:r1"]
    s3 --> s4
    t2["_:r1: ∃dependsOn.<br/>SensitiveStore"] --> s4
    s4 --> s5["[cax-sco]<br/>refund-worker a<br/>RequiresHumanApproval"]
    t3["_:r1 rdfs:subClassOf<br/>RequiresHumanApproval"] --> s5
```

Once those rules close over the dataset, a single triple pattern returns four IRIs (`ops:billing-api`, `ops:checkout`, `ops:payments-gateway`, and `ops:refund-worker`).

Those four IRIs form three equivalence classes under the known `owl:sameAs` relationships (without additional inequality axioms, OWL leaves further identities open):

```sparql
PREFIX ops: <https://ops.example/>

SELECT ?service WHERE {
  ?service a ops:RequiresHumanApproval .
}
ORDER BY ?service
```

If a stale automation script later asserts `ops:refund-worker a ops:AutoDeployEligible`, OWL 2 RL's disjointness rule (`cax-dw`) fires immediately and flags a contradiction against `ops:RequiresHumanApproval`.

To guarantee termination in forward chaining, OWL 2 RL forbids **right-hand existential restrictions** (*Service* ⊑ ∃*owner*.*Team*) and **right-hand disjunctions** (*A* ⊑ *B* ⊔ *C*). That restriction is why Chapter 4 expresses `∃ops:dependsOn.ops:SensitiveStore ⊑ ops:RequiresHumanApproval` as a one-way `rdfs:subClassOf` axiom instead of `owl:equivalentClass`, which would introduce a forbidden right-hand existential in the reverse direction. Forward chaining materializes concrete triples, so a right-hand existential forces the rule engine to invent fresh blank nodes ("there exists some anonymous team"). Whenever two existential rules form a cycle (every team has a lead who belongs to a team), forward chaining generates blank nodes forever without terminating. Forbidding right-hand existentials and disjunctions guarantees a finite fixpoint in `PTIME` data complexity.

Choose OWL 2 RL for operational knowledge graphs, entity resolution with `owl:sameAs`, transitive impact chains, and rule-based policy enforcement over instance data.

> **Check your intuition:** Why does OWL 2 RL forbid right-hand existential restrictions such as stating that every service has some owner team?
>
> **Answer:** Forward chaining materializes concrete triples in the ABox. Materializing a right-hand existential forces the engine to mint a fresh blank node, and cyclic rules would mint new blank nodes forever instead of terminating in a finite `PTIME` Datalog fixpoint.

### OWL 2 DL

**OWL 2 DL** provides the full decidable expressivity of the Description Logic [`SROIQ`](https://www.cs.ox.ac.uk/ian.horrocks/Publications/download/2006/HoKS06a.pdf) (Horrocks, Kutz, and Sattler, 2006) extended with concrete datatypes `(D)` (`SROIQ(D)`). It supports arbitrary combinations of disjunctions (*A* ⊔ *B*), complements (¬*A*), universal restrictions (∀*P*.*C*), qualified cardinality restrictions (≥ *n P*.*C*, ≤ *n P*.*C*), nominals, inverses, and property chains, subject to global regularity constraints and the **simple-role restriction** (cardinality axioms, self-restrictions, and certain property characteristics may reference only simple object properties, never transitive properties or properties implied by chains).

Consider a high-assurance deployment policy that none of the three tractable profiles can express completely. Every component is either an approved or a legacy component (both tracked), and a hardened service must depend only on approved components while running at least two replicas in distinct regions via a separate simple property `ops:hasReplicaIn` (because `ops:dependsOn` is transitive):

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
ops:ApprovedComponent rdfs:subClassOf ops:TrackedComponent .
ops:LegacyComponent   rdfs:subClassOf ops:TrackedComponent .

# Universal restriction + qualified cardinality on a simple property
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

Different axioms drive distinct DL inferences here. Proving `ops:Component rdfs:subClassOf ops:TrackedComponent` forces **case-splitting over the covering union** (*ApprovedComponent* ⊔ *LegacyComponent*) to verify that both branches entail `ops:TrackedComponent`, and deducing that any non-legacy component must belong to `ops:ApprovedComponent` likewise relies on that disjunction.

Separately, proving that a class combining `ops:HardenedService` with a dependency on `ops:LegacyComponent` is **unsatisfiable** applies universal propagation (∀*dependsOn*.*ApprovedComponent*) together with `owl:disjointWith`.

A DL classifier also catches numerical contradictions, such as a class requiring both at least two replicas and at most one replica in `ops:Region`.

Deciding consistency, class satisfiability, and class subsumption in full OWL 2 DL is `N2ExpTime-complete` in combined complexity and relies on tableaux, hypertableaux, or disjunctive consequence-based search. Production workloads bound DL runs with explicit time, work, or memory budgets.

Choose OWL 2 DL when an ontology genuinely relies on covering unions, negation, universal restrictions, or qualified cardinality counting, especially for TBox design auditing and clinical or formal domain modeling.

## Profile comparison

The five levels trade expressivity against algorithmic guarantees along a clear spectrum:

| Profile | Core strength | Complexity | Key exclusions |
|---|---|---|---|
| RDFS | Basic class and property inheritance. | PTIME data | Transitivity, inverses, equality, disjointness, restrictions. |
| OWL 2 EL | Classifying huge existential TBoxes. | PTIME combined | Disjunction, negation, universals, inverses, max cardinality. |
| OWL 2 QL | Query rewriting with zero materialization. | AC⁰ data | Transitivity, property chains, equality, left-hand conjunction. |
| OWL 2 RL | Forward-chaining rules over instance graphs. | PTIME data | Right-hand existentials, right-hand disjunction. |
| OWL 2 DL | Full decidable `SROIQ(D)` modeling. | N2ExpTime combined (consistency, satisfiability, subsumption) | Simple-role and regularity rules; needs budgets on hard inputs. |

## Practical reasoner optimizations

If core OWL 2 DL decision problems (consistency, satisfiability, and subsumption) are `N2ExpTime-complete` in the worst case, it is reasonable to ask how real reasoners such as **[ELK](https://doi.org/10.1007/s10817-013-9296-3)**, **[HermiT](https://doi.org/10.1007/s10817-014-9305-1)**, **[Konclude](https://doi.org/10.1016/j.websem.2014.06.003)**, and **Sparkles** classify ontologies with tens of thousands of classes in milliseconds or seconds.

Worst-case complexity measures adversarial inputs. Real engineering and biomedical ontologies are overwhelmingly Horn-shaped (intersections, existentials, and hierarchies) with sparse islands of disjunction or counting. Modern reasoners exploit that structure through seven algorithmic techniques:

- **Tiered and hybrid classification (Konclude, Sparkles):** pair fast consequence-based saturation with fallback DL reasoning so Horn-shaped axioms finish without disjunctive branching. Konclude couples adapted saturation with tableau reasoning, while Sparkles selects the lowest consequence-based tier the axioms require (polynomial-time OWL 2 EL saturation, then Horn-SHIQ saturation, before invoking bounded disjunctive DL rules on non-Horn axioms).
- **General Concept Inclusion (GCI) absorption:** rewrite general axioms (*C* ⊑ *D*) into definitions attached directly to named classes whenever possible. Without absorption, every GCI acts as a global disjunction (¬*C* ⊔ *D*) that forces a tableaux reasoner to branch on every single node in the model.
- **Hypertableaux and anywhere blocking (HermiT, Konclude):** hypertableaux replace blind binary disjunction splitting with hyperresolution rules that prune redundant branches, while anywhere blocking stops existential node expansion as soon as an identical label pattern appears anywhere in the candidate model.
- **Locality-based module extraction:** before running expensive checks for a target class or query, extract the minimal syntactic locality module of axioms that preserves every OWL 2 DL entailment over that signature, discarding unrelated parts of a huge ontology.
- **Told-subsumer and known-non-subsumption pruning:** classifying *n* classes naively tests *O*(*n*²) pairs. Reasoners harvest asserted superclasses and cache counter-models found during satisfiability checks to eliminate almost all pairwise tests before invoking search.
- **Parallel saturation (ELK, Konclude, Sparkles):** consequence-based EL and Horn saturation partitions class contexts across CPU cores so independent subsumption derivations run concurrently.
- **Incremental maintenance:** tracking axiom dependencies lets small ontology or ABox edits update only affected contexts or derived triples instead of reclassifying the entire graph from scratch.

## Fundamental limits beyond optimization

Optimizations bridge the gap for typical domain ontologies, yet two hard boundaries remain inherent to Description Logic:

- **Dense non-Horn combinations:** ontologies containing deeply nested disjunctions, large numerical cardinality bounds (such as `≥ 50` distinct fillers), or cyclic combinations of inverses, nominals, and universal restrictions still trigger exponential branching and state explosion. Engines with bounded DL modes protect availability through explicit time, work, width, or memory caps and report completeness flags on every run.
- **Full DL realization over massive ABoxes:** running full tableaux consistency and instance realization over tens of millions of instance triples can quickly exceed practical memory and latency limits. That mathematical boundary explains the standard multi-layer architecture used in production knowledge graphs: apply **OWL 2 EL or DL** to classify and audit the TBox, apply **OWL 2 RL, QL, or RDFS** to reason over large operational ABoxes, and apply **SHACL or ShEx** to validate closed-world data contracts.

## Materialization vs. query-time reasoning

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
  ops:refund-worker a ops:RequiresHumanApproval               [cax-sco]
    _:r1 rdfs:subClassOf ops:RequiresHumanApproval            (asserted in TBox)
    ops:refund-worker a _:r1                                  [cls-svf1]
      _:r1 owl:onProperty ops:dependsOn                       (asserted in TBox)
      _:r1 owl:someValuesFrom ops:SensitiveStore              (asserted in TBox)
      ops:ledger-db a ops:SensitiveStore                      [cax-sco]
        ops:PiiStore rdfs:subClassOf ops:SensitiveStore       (asserted in TBox)
        ops:ledger-db a ops:PiiStore                          (asserted in default)
      ops:refund-worker ops:dependsOn ops:ledger-db           [prp-trp]
        ops:dependsOn a owl:TransitiveProperty                (asserted in TBox)
        ops:refund-worker ops:dependsOn ops:billing-api       [eq-rep-o]
          ops:payments-gateway owl:sameAs ops:billing-api     (asserted in ops:telemetry-feed)
          ops:refund-worker ops:dependsOn ops:payments-gateway (asserted in default)
        ops:billing-api ops:dependsOn ops:ledger-db           (asserted in default)
```

Retracting `ops:telemetry-feed` removes the `owl:sameAs` premise and invalidates the proof cleanly. Conversely, a **Why-not** diagnosis reports which candidate rules matched partially and which exact missing premise prevented an expected triple from deriving.

### Minimal justifications for contradictions

When a TBox contains an unsatisfiable class or an ABox triggers a contradiction (such as asserting `ops:refund-worker a ops:AutoDeployEligible`), scanning thousands of ontology axioms by hand is impractical. A **minimal justification** isolates an inclusion-minimal subset of axioms that still entails the contradiction (removing any single axiom breaks the entailment, though another justification with a different axiom count may exist), pinpointing the exact conflicting definitions so authors can repair the root cause.

On the running operations platform, these pieces fit together in two layers: an OWL 2 EL or DL classifier audits the TBox schema for unsatisfiable classes before release, while OWL 2 RL closes the catalog and `ops:telemetry-feed` ABox so `ops:RequiresHumanApproval` derivations and `ops:AutoDeployEligible` contradictions come with inspectable proofs.

## In Sparkles

Sparkles implements both rule-based ABox reasoning and native Rust TBox classification in one engine, with no JVM required:

- **Rule-based reasoning (RDFS, OWL 2 RL, OWL 2 QL, SWRL, Jena rules, Datalog):** supports forward materialization into `urn:x-sparkles:inferred` (or layered canonical-equality storage), query-time demand derivation, OWL 2 QL rewriting, derivation trees, Why-not diagnostics, and entailment diffs. By default, reasoning reads only the default graph, so multi-graph examples configure named graphs such as `ops:telemetry-feed` explicitly in the reasoning inputs. See [Reasoning and rules](../features/reasoning-and-rules.md).
- **Tiered OWL 2 classification (`EL`, `Horn-SHIQ`, `DL`):** selects the lowest required consequence-based tier in native Rust (with bounded memory, work, and width caps and one-way fallbacks on overrun), caches kept taxonomies on disk, answers Manchester DL Queries, extracts locality modules, and isolates minimal unsatisfiability justifications. See [OWL 2 classification](../features/owl-classification.md).

In the browser UI, the Explore **Why is this inferred?** drawer traces rule-based derivations on the graph, and the Ontology Workbench displays the classified inferred class tree beside asserted definitions:

![Explore graph and Why is this inferred drawer tracing Alice Ng through Manager and Employee to Person via two rdfs9 subclass steps](../images/explore-why.png)

![Ontology workbench displaying the asserted class tree beside the classified inferred hierarchy](../images/ontology-inferred.png)

Continue to [Chapter 6: Validation with SHACL and ShEx](validation-and-shapes.md) to pair open-world inference with closed-world structural contracts that catch missing runbooks and malformed writes.

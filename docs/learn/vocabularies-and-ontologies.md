---
description: Learn vocabularies and ontologies from first principles, covering schemas versus ontologies, open-world semantics, no unique-name assumption, TBox versus ABox, RDFS limits, SKOS versus OWL, and OWL 2 Description Logic axioms.
---

# 4. Vocabularies, RDFS, and OWL

Domain rules rarely stay inside one query. When ten dashboards, audit scripts, and agents each hard-code their own definitions of transitive dependencies, entity aliases, or subtype hierarchies inside individual queries, one team forgets reverse aliases, another forgets a newly introduced store subclass, and answers drift apart silently.

An **ontology** moves those domain definitions out of ad-hoc queries and into the graph itself as formal logical statements. Unlike SQL DDL or JSON Schema, which validate record shapes against a closed template, an ontology defines shared meaning so every query and consumer derives the same classification. See [Graph databases, ontologies, and knowledge graphs](rdf-graphs.md#graph-databases-ontologies-and-knowledge-graphs) in Chapter 1 for how formal ontologies compose with graph databases and knowledge graphs and differ from closed-world application object layers.

This chapter builds on the shared operations dataset (`ops-catalog.trig` and `ops:telemetry-feed`) from [Chapter 1](rdf-graphs.md), where the refund worker (`ops:refund-worker`) omits a runbook and depends on a payments gateway that telemetry equates via `owl:sameAs` to the billing API and onward to the customer ledger PII store. At the end of [Chapter 3](sparql.md), determining whether the refund worker touches sensitive data required a hand-written property path alternating dependency and alias edges in both directions; by the end of this chapter, a compact OWL 2 TBox encodes the entire deployment policy once so both the refund worker and checkout service qualify for human approval automatically.

## Schemas vs. ontologies

Engineers arriving from SQL, Protocol Buffers, or JSON Schema often expect RDFS and OWL to behave like structural validators. Treating an ontology as a record schema produces constant surprises because the two solve completely different problems.

- **Structural schemas (SQL DDL, JSON Schema, Protobuf):** define the required shape of a complete record or table row. Their primary operation is **validation**: rejecting an incoming payload when a field is missing, misspelled, or carries the wrong type.
- **Ontologies (RDFS, OWL 2):** define a **formal logical theory** over a domain. Their primary operation is **entailment**: deriving new facts that follow logically from existing statements and detecting logical contradictions between axioms.

| Dimension | Structural schema | Ontology (RDFS / OWL 2) |
|---|---|---|
| Primary role | Validate concrete records against a template. | Define formal meaning and entail implicit facts. |
| Missing property | Rejected as a schema violation. | Treated as unknown information. |
| Extra property | Often rejected unless explicitly allowed. | Permitted freely; graphs stay open. |
| Storage format | External DDL or schema files. | Ordinary RDF triples stored beside the data. |

Because an ontology lives inside the RDF graph as triples, the same SPARQL query can inspect both asserted resources and the formal definitions governing them.

## Open-world semantics and identity

Two foundational logical assumptions separate RDF and OWL from relational databases and object-oriented type systems. Both exist because Semantic Web graphs merge incomplete knowledge authored by independent organizations.

### The Open-World Assumption (OWA)

Relational databases operate under the **Closed-World Assumption (CWA)**: if a row is absent from the `runbooks` table, the database concludes that the service has no runbook and rejects a query or constraint requiring one.

RDFS and OWL 2 operate under the **Open-World Assumption (OWA)**: the absence of a triple means the fact is **unknown**, never that it is false. In the shared operations catalog (`ops-catalog.trig`), `ops:refund-worker` has no `ops:runbook` triple. Under OWA, an OWL axiom stating that every service has at least one runbook raises zero error, because another team's graph might supply that runbook tomorrow.

OWA guarantees **monotonicity**: adding new triples to a graph can produce additional entailments, and can reveal contradictions, while never invalidating a previously proven logical consequence. Monotonicity is what makes merging graphs from separate teams safe.

### No Unique-Name Assumption (No-UNA)

Relational tables enforce the **Unique-Name Assumption (UNA)**: two distinct primary keys (`service_id = 12` and `service_id = 19`) always denote two distinct entities.

OWL 2 makes **no Unique-Name Assumption (No-UNA)**: two different IRIs (such as `ops:payments-gateway` and `ops:billing-api` from the operations catalog and telemetry feed) might denote two separate services, or they might be two names for the exact same service minted by different systems. Until explicit assertions (`owl:sameAs`, `owl:differentFrom`) or logical consequences (such as functional or inverse-functional properties, keys, or disjoint classes) prove them equal or distinct, a reasoner leaves their identity open.

| Situation in the graph | Closed-world relational view | Open-world OWL 2 view |
|---|---|---|
| Omitted triple (`ops:refund-worker ops:runbook ?x`) | Treated as absent or false; required constraints fail immediately. | Treated as unknown (OWA); another feed can supply the fact later. |
| Two distinct IRIs (`ops:payments-gateway`, `ops:billing-api`) | Treated as two separate entities by primary key (UNA). | Identity stays open (No-UNA) until `owl:sameAs`, `owl:differentFrom`, or axioms decide it. |

No-UNA turns cross-system entity resolution into a first-class logical operation. When `ops:telemetry-feed` asserts `ops:payments-gateway owl:sameAs ops:billing-api`, every fact about one IRI applies to the other without rewriting historical records or mutating upstream feeds.

See [Logic foundations](reasoning-and-proofs.md#logic-foundations) in Chapter 5 for the formal definitions of interpretations, models, entailment, monotonicity, soundness, completeness, and decidability.

## TBox and ABox

Description Logic divides an ontological knowledge base into two conceptual layers, both serialized as RDF triples:

- **TBox (Terminological Box):** the vocabulary and schema-level axioms defining classes, properties, and logical rules (for example, stating that every `ops:PiiStore` is an `ops:SensitiveStore`, or that `ops:dependsOn` is transitive). Some texts separate property axioms into an **RBox** (Role Box) beside the TBox.
- **ABox (Assertional Box):** instance-level assertions about concrete individuals (for example, `ops:ledger-db a ops:PiiStore` and `ops:checkout ops:dependsOn ops:billing-api`).

Separating terminology from instance assertions allows ontology authors to verify and classify a TBox *before a single instance record exists*. If a class definition contradicts itself in the TBox, an automated classifier catches the design defect immediately, and multiple independent ABoxes can reuse one audited TBox.

## RDF Schema and its limits

**[RDF Schema (RDFS)](https://www.w3.org/TR/rdf-schema/)** is the lightweight vocabulary layer sitting directly above RDF. It adds four inference primitives to the triple model:

- **Class hierarchy (`rdfs:subClassOf`):** every instance of a narrower class is also an instance of every broader class (`C ⊑ D`).
- **Property hierarchy (`rdfs:subPropertyOf`):** every edge using a narrower predicate implies an edge using the broader predicate (`P ⊑ Q`).
- **Domain (`rdfs:domain`):** whenever a triple uses predicate `P`, its subject is inferred to belong to the declared domain class.
- **Range (`rdfs:range`):** whenever a triple uses predicate `P`, its object is inferred to belong to the declared range class (or datatype).

To group the catalog's storage classes under shared parent classes, treat narrower data-access edges (`ops:readsFrom`) as dependencies, and classify endpoints of `ops:dependsOn` as architectural components, the following RDFS TBox entails that the ledger database is both an `ops:SensitiveStore` and an `ops:DataStore` without changing the asserted catalog:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:SensitiveStore rdfs:subClassOf ops:DataStore .
ops:PiiStore       rdfs:subClassOf ops:SensitiveStore .
ops:CacheStore     rdfs:subClassOf ops:DataStore .

ops:readsFrom rdfs:subPropertyOf ops:dependsOn .
ops:dependsOn rdfs:domain ops:Component ;
              rdfs:range  ops:Component .
```

### Domain and range as inference rules

Because RDFS operates under open-world entailment, `rdfs:domain` and `rdfs:range` **infer types** instead of validating inputs.

Suppose a new triple asserts that `ops:worker-9` depends on `ops:ledger-db` without assigning any class to the worker. RDFS never rejects the write; it entails that the worker belongs to `ops:Component`.

The same rule creates a subtle modeling hazard: overly narrow `rdfs:domain` declarations pollute graphs with unintended types whenever predicates are reused broadly across unrelated resources.

> **Check your intuition:** The operations TBox declares `ops:dependsOn rdfs:domain ops:Component`. If an engineer accidentally asserts that `ops:team-payments` depends on `ops:ledger-db`, does RDFS reject the triple?
>
> **Answer:** No. Under open-world semantics, `rdfs:domain` acts as an inference rule rather than a write check, so RDFS silently entails `ops:team-payments a ops:Component` instead of raising an error.

### Limits of RDFS expressivity

RDFS deliberately stays minimal so its closure is tiny and trivial to compute. Five routine requirements on the operations graph expose its exact ceiling:

1. **Transitivity and inverse edges:** RDFS cannot state that `ops:dependsOn` chains across multiple hops (connecting `ops:checkout` to `ops:ledger-db`), nor that `ops:dependedOnBy` is its exact reverse.
2. **Multi-predicate property chains:** RDFS cannot compose two distinct predicates into one relationship, such as inferring that a service depending on a component affected by an incident is `ops:impactedBy` that incident.
3. **Entity identity:** RDFS has no equality primitive (`owl:sameAs`) and no inequality primitive (`owl:differentFrom`), so `ops:payments-gateway` and `ops:billing-api` remain disconnected nodes.
4. **Mutually exclusive classes and contradictions:** RDFS has no class negation or disjointness. It can never state that two deployment-policy classes, `ops:AutoDeployEligible` and `ops:RequiresHumanApproval`, cannot overlap; outside recognized datatype clashes under D-entailment (such as an ill-typed literal), an RDFS graph cannot express logical contradictions.
5. **Intensional class definitions:** RDFS supports only **extensional** membership (explicitly asserting instance types or inheriting up `rdfs:subClassOf`). It cannot define a class by logical conditions on its outgoing edges, such as "every component that depends on at least one sensitive store."

## SKOS taxonomies vs. OWL classes

Before reaching for formal logic, teams often need controlled vocabularies for navigation, tagging, and multilingual search. **[SKOS](https://www.w3.org/TR/skos-reference/)** (Simple Knowledge Organization System) models informal **concept schemes** without imposing set-theoretic inheritance.

| Dimension | SKOS (`skos:Concept`) | OWL (`owl:Class`) |
|---|---|---|
| Primary purpose | Editorial navigation, tagging, synonyms, multilingual labels. | Formal logical definitions, classification, contradiction checks. |
| Hierarchy relation | `skos:broader` and `skos:narrower` (loose topic grouping). | `rdfs:subClassOf` (strict mathematical subset). |
| Instance link | Resources link via domain predicates like `dcterms:subject`. | Individuals belong to classes via `rdf:type`. |

Consider a security taxonomy where `"Databases"` is `skos:broader` than `"Backup strategy"`. That link helps a search interface group related runbooks cleanly. Modeling the same pair with `rdfs:subClassOf` would be logically false, because a backup strategy is not a kind of database.

For the operations runbooks, a SKOS concept scheme groups PCI compliance (`ops:topic-pci`) under a broader security topic (`ops:topic-security`) alongside search synonyms:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

ops:topic-pci a skos:Concept ;
    skos:prefLabel "PCI compliance"@en ;
    skos:altLabel "Cardholder data"@en ;
    skos:broader ops:topic-security .
```

Use SKOS for editorial thesauri, facets, and synonym lists. Use OWL classes when every member of a subclass must strictly satisfy every logical axiom declared on its superclass. Both layers coexist cleanly in one graph; [Chapter 7: Ontology alignment](ontology-alignment.md) shows how SKOS mapping predicates, SSSOM records, and one-way OWL bridges connect independent vocabularies without triggering unintended equivalence entailments.

## OWL 2 and Description Logic

**OWL 2** (Web Ontology Language), defined in the W3C [OWL 2 Structural Specification](https://www.w3.org/TR/owl2-syntax/) and [OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/), addresses every limit of RDFS by grounding RDF vocabularies in **Description Logic (DL)**, a family of decidable fragments of first-order logic. Description Logic organizes knowledge into three primitives: **classes** (unary predicates denoting sets of individuals, called *concepts* in DL literature), **properties** (binary relations between individuals or between individuals and literals, called *roles*), and **individuals** (named entities).

### Extensional vs. intensional definitions

Manually tagging every service with `ops:RequiresHumanApproval` is an **extensional** definition: membership is defined solely by listing instances one by one. Whenever a dependency changes, manual tags go stale.

An **intensional** definition specifies the logical criteria that qualify an individual for class membership:

- **Necessary condition (`rdfs:subClassOf`, written *C* ⊑ *E*):** every member of *C* must satisfy expression *E*, though satisfying *E* alone does not place an individual into *C*.
- **Necessary and sufficient condition (`owl:equivalentClass`, written *C* ≡ *E*):** an individual belongs to *C* if and only if it satisfies *E*. A reasoner automatically classifies any matching individual (and any matching subclass) under *C*.

### Property characteristics and chains

OWL 2 enriches predicates (distinguishing **object properties** linking individuals from **datatype properties** linking individuals to literals) with algebraic axioms:

- **Transitivity (`owl:TransitiveProperty`):** if *x P y* and *y P z*, then *x P z*. Declaring `ops:dependsOn` transitive closes arbitrary dependency chains automatically.
- **Inverse properties (`owl:inverseOf`, written *P*⁻):** *x P y* implies *y Q x*. Exposing `ops:dependedOnBy` as the inverse of `ops:dependsOn` answers reverse-impact lookups without storing duplicate edges.
- **Symmetry (`owl:SymmetricProperty`):** *x P y* implies *y P x* (useful for peer peering links or co-location).
- **Functionality (`owl:FunctionalProperty`):** each subject has at most one value for *P*. Because of No-UNA, if a functional object property links *x* to both *a* and *b*, OWL 2 infers `a owl:sameAs b` instead of throwing an error, contradicting only when *a* and *b* are proven distinct (via `owl:differentFrom`, disjoint classes, or distinct literal values on a functional datatype property).
- **Property chains (`owl:propertyChainAxiom`, written *P*₁ ∘ *P*₂ ⊑ *R*):** composes a sequence of distinct predicates into one target predicate. Declaring the chain `ops:dependsOn` followed by `ops:affectedBy` (the inverse of incident-affect edges) as a sub-property of `ops:impactedBy` propagates incidents upstream across every transitive dependency.

### Existential vs. universal restrictions

Description Logic builds anonymous class expressions by restricting what an individual connects to along a property. Two quantifiers form the core of OWL 2 class expressions, and confusing them is the single most common modeling mistake in OWL:

- **Existential restriction (∃*P*.*C*, `owl:someValuesFrom`):** denotes the set of all individuals having **at least one** *P* edge pointing to an instance of *C*. Declaring `∃ops:dependsOn.ops:SensitiveStore` as a subclass of `ops:RequiresHumanApproval` captures every component with at least one sensitive dependency.
- **Universal restriction (∀*P*.*C*, `owl:allValuesFrom`):** denotes the set of all individuals whose *P* edges, **if any exist at all**, point **only** to instances of *C*.

![Comparison grid of existential and universal OWL restrictions under the Open-World Assumption across three service graphs, showing why unasserted edges leave universal restrictions unknown without a range or closure axiom](../images/learn-owa-quantifiers.svg)

Two sharp logical consequences distinguish ∀*P*.*C* from ∃*P*.*C* under the Open-World Assumption:

1. **Vacuous truth versus missing triples:** within a specific mathematical interpretation where an individual has *zero* `ops:dependsOn` successors, that individual satisfies ∀*dependsOn*.*ApprovedService* vacuously (no counterexample successor exists) and fails ∃*dependsOn*.*ApprovedService* (no witness successor exists). However, merely having zero *asserted* triples in an OWL graph entails neither universal satisfaction nor existential failure under OWA, because the ontology still admits models with additional unasserted dependencies. An OWL reasoner entails `∀ops:dependsOn.ops:ApprovedService` when axioms guarantee every possible target belongs to `ops:ApprovedService`, for example via a range axiom (`ops:dependsOn rdfs:range ops:ApprovedService`), or via a closure axiom or max-0 cardinality on a simple (non-transitive) property.
2. **Propagation versus recognition:** asserting that *x* belongs to ∀*P*.*C* alongside an edge *x P y* forces the reasoner to infer that *y* belongs to *C* (propagating types onto targets). Conversely, seeing three edges from *x* along *P* whose targets all belong to *C* still does *not* prove *x* satisfies ∀*P*.*C* under OWA, because an unknown fourth edge might exist outside the graph.

> **Check your intuition:** Consider a standalone service with zero asserted `ops:dependsOn` triples in an OWL graph. Does the ontology entail membership in `∀ops:dependsOn.ops:ApprovedService`, membership in `∃ops:dependsOn.ops:ApprovedService`, both, or neither?
>
> **Answer:** Neither. Under the Open-World Assumption, zero asserted triples rule out neither an unasserted unapproved dependency (which falsifies ∀) nor the absence of any approved dependency (which falsifies ∃). Vacuous truth of ∀*dependsOn*.*ApprovedService* holds inside an interpretation known to have zero successors, while in an OWL knowledge base the universal restriction is entailed when axioms guarantee every target is an `ops:ApprovedService` (such as `ops:dependsOn rdfs:range ops:ApprovedService`), even if successors remain unknown.

### Boolean constructors, cardinality, and disjointness

OWL 2 combines named classes and restrictions using set-theoretic operators and counting constraints:

- **Intersection (*A* ⊓ *B*, `owl:intersectionOf`):** individuals belonging to both *A* and *B*.
- **Union (*A* ⊔ *B*, `owl:unionOf`):** individuals belonging to *A*, *B*, or both.
- **Complement (¬*A*, `owl:complementOf`):** every individual in the domain that does not belong to *A*.
- **Disjointness (*A* ⊓ *B* ⊑ ⊥, `owl:disjointWith`):** declares that no individual can belong to both classes simultaneously. Asserting membership in both turns the ontology inconsistent.
- **Qualified cardinality (≥ *n P*.*C*, ≤ *n P*.*C*, = *n P*.*C*):** constrains how many *distinct* instances of *C* an individual relates to via *P* (such as requiring a high-availability service to have at least two replicas in distinct regions). Under No-UNA, proving ≥ 2 requires proving that two targets are distinct (via `owl:differentFrom` or disjoint classes), and ≤ 1 merges two targets via `owl:sameAs` unless axioms prove them distinct.

### Operations policy in OWL 2

Combining these axioms encodes the entire deployment and incident policy directly in RDF Turtle:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Class hierarchy
ops:SensitiveStore rdfs:subClassOf ops:DataStore .
ops:PiiStore       rdfs:subClassOf ops:SensitiveStore .
ops:CacheStore     rdfs:subClassOf ops:DataStore .

# Property axioms: transitivity, inverses, and composition
ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
ops:dependedOnBy a owl:ObjectProperty ;
    owl:inverseOf ops:dependsOn .
ops:affectedBy a owl:ObjectProperty ;
    owl:inverseOf ops:affects .
ops:impactedBy a owl:ObjectProperty ;
    owl:propertyChainAxiom ( ops:dependsOn ops:affectedBy ) .

# Sufficient condition via left-hand existential restriction (valid in OWL 2 RL)
ops:RequiresHumanApproval a owl:Class .
[ a owl:Restriction ;
  owl:onProperty ops:dependsOn ;
  owl:someValuesFrom ops:SensitiveStore ]
    rdfs:subClassOf ops:RequiresHumanApproval .

# Mutual exclusion for contradiction detection
ops:AutoDeployEligible a owl:Class ;
    owl:disjointWith ops:RequiresHumanApproval .
```

```mermaid
flowchart TD
    subgraph abox["ABox: Operations Instances"]
        direction TB
        rw["ops:refund-worker"] -->|"ops:dependsOn"| pg["ops:payments-gateway"]
        pg <-->|"owl:sameAs"| ba["ops:billing-api"]
        ba -->|"ops:dependsOn"| ldb["ops:ledger-db"]
    end
    subgraph tbox["TBox: Schema & Policy Axioms"]
        direction TB
        piiC["ops:PiiStore"] -->|"rdfs:subClassOf"| sensC["ops:SensitiveStore"]
        sensC -->|"rdfs:subClassOf"| dsC["ops:DataStore"]
        restr["∃dependsOn.<br/>SensitiveStore"] -->|"rdfs:subClassOf"| rha["RequiresHuman<br/>Approval"]
        rha -. "owl:disjointWith" .-> ade["AutoDeploy<br/>Eligible"]
    end
    ldb -->|"rdf:type"| piiC
    sensC -->|"fills"| restr
```

Writing the approval rule as a one-way subclass inclusion (`∃ops:dependsOn.ops:SensitiveStore ⊑ ops:RequiresHumanApproval`) instead of `owl:equivalentClass` keeps the TBox inside the tractable OWL 2 RL profile, which allows existential restrictions on the left-hand side of subclass axioms and forbids them on the right-hand side or inside equivalence axioms. Nothing in those triples mentions `ops:refund-worker` or `ops:checkout` by name, yet together with `ops-catalog.trig` they logically entail every indirect exposure and flag any conflicting auto-deploy tag. Combining the TBox above with the ABox catalog from Chapter 1 completes the formal model that Chapter 5 feeds into a reasoner.

## In Sparkles

Sparkles loads OWL 2 ontologies authored in Turtle, Functional-Style Syntax, Manchester Syntax, RDF/XML, and OBO alongside instance quads in the same dataset. Its browser [Ontology and schema workbench](../features/ui-ontology-workbench.md) edits OWL classes, Manchester class expressions, property chains, and SKOS concept schemes directly on live commits.

Continue to [Chapter 5: Inference, profiles, and proofs](reasoning-and-proofs.md) to see how reasoners compute entailments from these axioms, why full OWL 2 DL is computationally hard, how the W3C profiles trade expressivity for speed, and how modern reasoners stay fast on real ontologies.

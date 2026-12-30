---
description: Learn how RDFS, SKOS, and OWL 2 encode shared domain rules directly inside an RDF graph, covering open-world semantics, schema vs. instance layers, taxonomies, and logical class definitions.
---

# Vocabularies, RDFS, and OWL

An RDF graph stores assertions about individual entities, while the meaning of its classes and relationships stays implicit unless a shared vocabulary defines them formally. Without a machine-readable terminology layer, every downstream query duplicates domain classifications, subclass chains, and equivalence rules in application code, drifting out of sync as the taxonomy grows.

A Semantic Web **ontology** separates shared domain terminology (its schema layer, called a **TBox**) from instance data (**ABox**) while storing both inside the RDF graph ([Graphs, IRIs, and triples](rdf-graphs.md#graph-databases-ontologies-and-knowledge-graphs)). In [Querying and updating with SPARQL](sparql.md), tracing whether `ops:refund-worker` reaches `ops:ledger-db` across `ops-catalog.trig` and `ops:telemetry-feed` required a hand-written path alternating dependency and `owl:sameAs` edges. Encoding those class hierarchies, transitive properties, and classification rules once in RDFS and OWL 2 lets a reasoner supporting the required OWL 2 rules, such as OWL 2 RL, derive the same memberships directly from the graph. Lighter profiles such as RDFS and OWL 2 QL do not cover all OWL 2 constructs, including transitive property closure.

## Schemas vs. ontologies

Engineers arriving from SQL, Protocol Buffers, or JSON Schema often expect RDFS and OWL to behave like structural validators. Treating an ontology as a record schema produces constant surprises because the two solve different problems.

- **Structural schemas (SQL DDL, JSON Schema, Protobuf):** define the required shape of a complete record or table row. Their primary operation is **validation**: rejecting an incoming payload when a field is missing, misspelled, or carries the wrong type.
- **Ontologies (RDFS, OWL 2):** define a **formal logical theory** over a domain. Their primary operation is **entailment**: deriving new facts that follow logically from existing statements and detecting logical contradictions between axioms.

| Aspect | Structural schema | Ontology (RDFS / OWL 2) |
|---|---|---|
| Primary role | Validate concrete records against a template. | Define formal meaning and entail implicit facts. |
| Missing property | Rejected as a schema violation. | Treated as unknown information. |
| Extra property | Often rejected unless explicitly allowed. | Permitted freely; graphs stay open. |
| Storage format | External DDL or schema files. | Ordinary RDF triples stored beside the data. |

Because an ontology lives inside the RDF graph as triples, the same SPARQL query can inspect both asserted resources and the formal definitions governing them.

## Open-world semantics and identity

RDF and OWL omit two assumptions built into relational databases and object-oriented type systems, because Semantic Web graphs merge incomplete knowledge authored by independent organizations.

### Open-World Assumption (OWA)

Relational databases follow the **Closed-World Assumption (CWA)**: if a row is absent from the `runbooks` table, the database concludes that the service has no runbook and rejects a query or constraint requiring one.

RDFS and OWL 2 use the **Open-World Assumption (OWA)**: the absence of a triple means the fact is **unknown**, never that it is false. In the shared operations catalog (`ops-catalog.trig`), `ops:refund-worker` has no `ops:runbook` triple. Under OWA, an OWL axiom stating that every service has at least one runbook raises no error, because another team's graph might supply that runbook tomorrow.

OWA guarantees **monotonicity**: adding new triples to a graph can produce additional entailments, and can reveal contradictions, while never invalidating a previously proven logical consequence. Monotonicity is what makes merging graphs from separate teams safe.

### No Unique-Name Assumption (No-UNA)

Relational tables enforce the **Unique-Name Assumption (UNA)**: two distinct primary keys (`service_id = 12` and `service_id = 19`) always denote two distinct entities.

OWL 2 makes **no Unique-Name Assumption (No-UNA)**. Two different IRIs such as `ops:payments-gateway` and `ops:billing-api` might name two separate services or the same service from different systems. Until explicit assertions (`owl:sameAs`, `owl:differentFrom`) or logical axioms prove them equal or distinct, a reasoner leaves their identity open.

| Case | Closed-world (SQL) | Open-world (OWL 2) |
|---|---|---|
| Missing `ops:runbook` on `ops:refund-worker` | Treated as absent or false; required constraints fail immediately. | Treated as unknown (OWA); another feed can supply the fact later. |
| Two IRIs (`ops:payments-gateway`, `ops:billing-api`) | Treated as two separate entities by primary key (UNA). | Identity stays open (No-UNA) until `owl:sameAs`, `owl:differentFrom`, or axioms decide it. |

No-UNA turns cross-system entity resolution into a native logical operation. When `ops:telemetry-feed` asserts `ops:payments-gateway owl:sameAs ops:billing-api`, every fact about one IRI applies to the other without rewriting historical records or mutating upstream feeds.

See [Logic foundations](logic-foundations.md) for the formal definitions of interpretations, models, entailment, monotonicity, soundness, completeness, and decidability.

## TBox, RBox, and ABox

Ontology literature borrows three shorthand names from [Description Logic](https://arxiv.org/abs/1201.4089) (the formal logic behind [OWL 2](https://www.w3.org/TR/owl2-primer/), introduced below) to divide an ontological knowledge base into schema rules and instance facts, even though all three are serialized as RDF triples:

- **TBox (Terminological Box):** vocabulary and schema-level axioms defining classes and how categories relate (for example, stating that every `ops:PiiStore` is an `ops:SensitiveStore`).
- **RBox (Role Box):** schema-level axioms specifically about properties, such as declaring `ops:dependsOn` transitive or composing a property chain. Many introductions group the RBox with the TBox.
- **ABox (Assertional Box):** instance-level assertions about concrete individuals (for example, `ops:ledger-db a ops:PiiStore` and `ops:checkout ops:dependsOn ops:billing-api`).

Separating terminology from instance assertions allows ontology authors to verify and classify a TBox *before a single instance record exists*. If a class definition contradicts itself in the TBox, an automated classifier catches the design defect immediately, and multiple independent ABoxes can reuse one audited TBox.

## RDF Schema (RDFS)

**[RDF Schema (RDFS)](https://www.w3.org/TR/rdf-schema/)** is the lightweight vocabulary layer sitting directly above RDF. It adds four inference primitives to the triple model:

- **Class hierarchy (`rdfs:subClassOf`):** every instance of a narrower class is also an instance of every broader class (written $C \sqsubseteq D$, read "$C$ is a subclass of $D$").
- **Property hierarchy (`rdfs:subPropertyOf`):** every edge using a narrower predicate implies an edge using the broader predicate (written $P \sqsubseteq Q$, read "$P$ is a subproperty of $Q$").
- **Domain (`rdfs:domain`):** whenever a triple uses predicate `P`, its subject is inferred to belong to the declared domain class.
- **Range (`rdfs:range`):** whenever a triple uses predicate `P`, its object is inferred to belong to the declared range class (or datatype).

The RDFS TBox below groups storage classes under shared parents, treats `ops:readsFrom` edges as dependencies, and classifies endpoints of `ops:dependsOn` as components. Together with `ops-catalog.trig`, it entails that the ledger database is both an `ops:SensitiveStore` and an `ops:DataStore` without editing the catalog:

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

Because RDFS uses open-world entailment, `rdfs:domain` and `rdfs:range` **infer types** instead of validating inputs.

Suppose a new triple asserts that `ops:worker-9` depends on `ops:ledger-db` without assigning any class to the worker. RDFS never rejects the write; it entails that the worker belongs to `ops:Component`.

The same rule creates a subtle modeling hazard: overly narrow `rdfs:domain` declarations pollute graphs with unintended types whenever predicates are reused broadly across unrelated resources.

> **Check your intuition:** The operations TBox declares `ops:dependsOn rdfs:domain ops:Component`. If an engineer accidentally asserts that `ops:team-payments` depends on `ops:ledger-db`, does RDFS reject the triple?

<details>
<summary>Reveal answer</summary>

No. Under open-world semantics, `rdfs:domain` is an inference rule instead of a write check, so RDFS entails `ops:team-payments a ops:Component` rather than raising an error.

</details>

### Expressivity limits

RDFS keeps its rule set small so closure computation stays fast, leaving several modeling requirements outside the language:

1. **Transitivity and inverse edges:** RDFS cannot state that `ops:dependsOn` chains across multiple hops (connecting `ops:checkout` to `ops:ledger-db`), nor that `ops:dependedOnBy` is its exact reverse.
2. **Multi-predicate property chains:** RDFS cannot compose two distinct predicates into one relationship, such as inferring that a service depending on a component affected by an incident is `ops:impactedBy` that incident.
3. **Entity identity:** RDFS has no equality primitive (`owl:sameAs`) and no inequality primitive (`owl:differentFrom`), so `ops:payments-gateway` and `ops:billing-api` remain disconnected nodes.
4. **Mutually exclusive classes and contradictions:** RDFS has no class negation or disjointness, so it cannot forbid overlap between `ops:AutoDeployEligible` and `ops:RequiresHumanApproval`. Outside datatype clashes under D-entailment (the semantics of recognized datatypes, including value equality and ill-typed literals, defined independently of RDFS), RDFS cannot express contradictions.
5. **Intensional class definitions:** RDFS supports only **extensional** membership (explicitly asserting instance types or inheriting up `rdfs:subClassOf`). It cannot define a class by logical conditions on its outgoing edges, such as "every component that depends on at least one sensitive store."

## SKOS taxonomies vs. OWL classes

Before reaching for formal logic, teams often need controlled vocabularies for navigation, tagging, and multilingual search. **[SKOS](https://www.w3.org/TR/skos-reference/)** (Simple Knowledge Organization System) models informal **concept schemes** without imposing set-theoretic inheritance.

| Aspect | SKOS (`skos:Concept`) | OWL (`owl:Class`) |
|---|---|---|
| Primary purpose | Editorial navigation, tagging, synonyms, multilingual labels. | Formal logical definitions, classification, contradiction checks. |
| Hierarchy relation | `skos:broader` and `skos:narrower` (loose topic grouping). | `rdfs:subClassOf` (strict mathematical subset). |
| Instance link | Resources link via domain predicates like `dcterms:subject`. | Individuals belong to classes via `rdf:type`. |

Consider a security taxonomy where `"Databases"` is `skos:broader` than `"Backup strategy"`. That link helps a search interface group related runbooks. Modeling the same pair with `rdfs:subClassOf` would be logically false, because a backup strategy is not a kind of database.

For the operations runbooks, a SKOS concept scheme groups PCI compliance (`ops:topic-pci`) under a broader security topic (`ops:topic-security`) alongside search synonyms:

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

ops:topic-pci a skos:Concept ;
    skos:prefLabel "PCI compliance"@en ;
    skos:altLabel "Cardholder data"@en ;
    skos:broader ops:topic-security .
```

Use SKOS for editorial thesauri, facets, and synonym lists. Use OWL classes when every member of a subclass must strictly satisfy every logical axiom declared on its superclass.

Both layers coexist in one graph. [Ontology alignment](ontology-alignment.md) shows how SKOS mapping predicates, SSSOM records, and one-way OWL bridges connect independent vocabularies without triggering unintended equivalence entailments.

## OWL 2 and Description Logic

**OWL 2** (Web Ontology Language), introduced in the [W3C OWL 2 Primer](https://www.w3.org/TR/owl2-primer/) and defined in the [OWL 2 Structural Specification](https://www.w3.org/TR/owl2-syntax/) and [OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/), removes those RDFS limits by grounding vocabularies in **Description Logic (DL)**, a family of decidable fragments of first-order logic (meaning a reasoner is guaranteed to halt in finite time with a definite yes or no answer on every finite input).

Description Logic builds every axiom from three primitives: **classes** (unary predicates denoting sets of individuals, called *concepts*), **properties** (binary relations, called *roles*), and **individuals** (named entities).

### Extensional vs. intensional definitions

Manually tagging every service with `ops:RequiresHumanApproval` is an **extensional** definition: membership is defined solely by listing instances one by one. Whenever a dependency changes, manual tags go stale.

An **intensional** definition specifies the logical criteria that qualify an individual for class membership:

- **Necessary condition (`rdfs:subClassOf`, written $C \sqsubseteq E$):** every member of $C$ must satisfy expression $E$, though satisfying $E$ alone does not place an individual into $C$.
- **Necessary and sufficient condition (`owl:equivalentClass`, written $C \equiv E$):** an individual belongs to $C$ if and only if it satisfies $E$. A reasoner automatically classifies any matching individual (and any matching subclass) under $C$.

### Property characteristics and chains

OWL 2 enriches predicates (distinguishing **object properties** linking individuals from **datatype properties** linking individuals to literals) with algebraic axioms:

- **Transitivity (`owl:TransitiveProperty`):** if $P(x, y)$ and $P(y, z)$, then $P(x, z)$. Declaring `ops:dependsOn` transitive closes arbitrary dependency chains automatically.
- **Inverse properties (`owl:inverseOf`, written $P^-$):** $P(x, y)$ implies $Q(y, x)$. Exposing `ops:dependedOnBy` as the inverse of `ops:dependsOn` answers reverse-impact lookups without storing duplicate edges.
- **Symmetry (`owl:SymmetricProperty`):** $P(x, y)$ implies $P(y, x)$ (useful for peer peering links or co-location).
- **Functionality (`owl:FunctionalProperty`):** each subject has at most one value for $P$. Under No-UNA, linking $x$ to both $a$ and $b$ via a functional object property infers `a owl:sameAs b`. A contradiction arises only when axioms prove $a$ and $b$ distinct (via `owl:differentFrom`, disjoint classes, or distinct literal values on a functional datatype property).
- **Property chains (`owl:propertyChainAxiom`, written $P_1 \circ P_2 \sqsubseteq R$, where $\circ$ means "followed by"):** composes distinct predicates into one relation. Chaining `ops:dependsOn` with `ops:affectedBy` into `ops:impactedBy` propagates incidents upstream across every dependency.

### Existential vs. universal restrictions

Description Logic builds anonymous class expressions by restricting what an individual connects to along a property. Two quantifiers form the core of OWL 2 class expressions, and confusing them is the single most common modeling mistake in OWL:

- **Existential restriction ($\exists P.C$, `owl:someValuesFrom`):** denotes the set of all individuals having **at least one** $P$ edge pointing to an instance of $C$. Declaring $\exists \text{dependsOn}.\text{SensitiveStore}$ as a subclass of `ops:RequiresHumanApproval` captures every component with at least one sensitive dependency.
- **Universal restriction ($\forall P.C$, `owl:allValuesFrom`):** denotes the set of all individuals whose $P$ edges, **if any exist at all**, point **only** to instances of $C$.

![Comparison grid of existential and universal OWL restrictions under the Open-World Assumption across three service graphs, showing why unasserted edges leave universal restrictions unknown without a range or closure axiom](../images/learn-owa-quantifiers.svg)

Under the Open-World Assumption, universal and existential restrictions diverge on missing edges:

1. **Vacuous truth versus missing triples:** inside an interpretation where an individual has zero `ops:dependsOn` edges, it satisfies $\forall \text{dependsOn}.\text{ApprovedService}$ vacuously and fails $\exists \text{dependsOn}.\text{ApprovedService}$.

   In an OWL graph, however, omitting `ops:dependsOn` triples entails neither one, because other models can add unasserted dependencies. Entailing $\forall \text{dependsOn}.\text{ApprovedService}$ requires axioms guaranteeing every target is approved, such as `rdfs:range`, a closure axiom, or max-0 cardinality on a simple (non-transitive) property.
2. **Propagation versus recognition:** asserting that $x$ belongs to $\forall P.C$ beside an edge $P(x, y)$ forces the reasoner to infer that $y$ belongs to $C$. Seeing three edges from $x$ along $P$ whose targets all belong to $C$ still does *not* prove $x$ satisfies $\forall P.C$ under OWA, because an unknown fourth edge might exist.

> **Check your intuition:** Consider a standalone service with no asserted `ops:dependsOn` triples in an OWL graph. Does the ontology entail membership in $\forall \text{dependsOn}.\text{ApprovedService}$, membership in $\exists \text{dependsOn}.\text{ApprovedService}$, both, or neither?

<details>
<summary>Reveal answer</summary>

Neither. Under the Open-World Assumption, having no asserted triples rules out neither an unasserted unapproved dependency (which falsifies $\forall$) nor the absence of any approved dependency (which falsifies $\exists$). Vacuous truth of $\forall \text{dependsOn}.\text{ApprovedService}$ holds inside an interpretation known to have no successors, while in an OWL knowledge base the universal restriction is entailed when axioms guarantee every target is an `ops:ApprovedService` (such as `ops:dependsOn rdfs:range ops:ApprovedService`), even if successors remain unknown.

</details>

### Boolean constructors, cardinality, and disjointness

OWL 2 combines named classes and restrictions using set-theoretic operators and counting constraints:

- **Intersection ($A \sqcap B$, `owl:intersectionOf`):** individuals belonging to both $A$ and $B$.
- **Union ($A \sqcup B$, `owl:unionOf`):** individuals belonging to $A$, $B$, or both.
- **Complement ($\neg A$, `owl:complementOf`):** every individual in the domain that does not belong to $A$.
- **Disjointness ($A \sqcap B \sqsubseteq \bot$, where $\bot$ is the empty class `owl:Nothing`, written `owl:disjointWith`):** declares that no individual can belong to both classes simultaneously. Asserting membership in both turns the ontology inconsistent.
- **Qualified cardinality (${\ge}\,n\,P.C$, ${\le}\,n\,P.C$, ${=}\,n\,P.C$):** constrains how many *distinct* instances of $C$ an individual relates to via $P$ (such as requiring a high-availability service to have at least two replicas in distinct regions).

  Under No-UNA, proving ${\ge}\,2$ requires proving that two targets are distinct (via `owl:differentFrom` or disjoint classes), and ${\le}\,1$ merges two targets via `owl:sameAs` unless axioms prove them distinct.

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

Writing the approval rule as a one-way subclass inclusion ($\exists \text{dependsOn}.\text{SensitiveStore} \sqsubseteq \text{RequiresHumanApproval}$) keeps the TBox inside the tractable OWL 2 RL profile (a restricted subset with polynomial-time data complexity for fixed rules and queries, covered in [Inference, profiles, and proofs](reasoning-and-proofs.md)). OWL 2 RL allows existential restrictions on the left-hand side of subclass axioms and forbids them on the right-hand side or inside `owl:equivalentClass`.

Nothing in these triples mentions `ops:refund-worker` or `ops:checkout` by name, yet together with `ops-catalog.trig` they entail every indirect exposure and flag conflicting auto-deploy tags. Combining this TBox with the catalog from [Graphs, IRIs, and triples](rdf-graphs.md) forms the input for model-theoretic entailment in [Logic foundations](logic-foundations.md) and automated derivation in [Inference, profiles, and proofs](reasoning-and-proofs.md).

## In Sparkles

Sparkles loads OWL 2 ontologies authored in Turtle, Functional-Style Syntax, Manchester Syntax, RDF/XML, and OBO alongside instance quads in the same dataset. Its browser [Ontology and schema workbench](../features/ui-ontology-workbench.md) edits OWL classes, Manchester class expressions, property chains, and SKOS concept schemes directly on live commits.

Continue to [Logic foundations](logic-foundations.md) to ground these axioms in model theory, entailment, soundness, completeness, and Description Logic complexity before turning to reasoner algorithms in [Inference, profiles, and proofs](reasoning-and-proofs.md).

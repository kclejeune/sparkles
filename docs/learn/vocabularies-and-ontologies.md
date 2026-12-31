---
description: Learn how RDFS, SKOS, and OWL 2 encode shared domain rules directly inside an RDF graph, covering open-world semantics, schema vs. instance layers, taxonomies, and logical class definitions.
---

# Vocabularies, RDFS, and OWL

An RDF graph stores assertions about individual entities, while the meaning of its classes and relationships stays implicit unless a shared vocabulary defines them formally. Without a machine-readable terminology layer, every downstream query duplicates domain classifications, subclass chains, and equivalence rules in application code, drifting out of sync as the taxonomy grows.

A Semantic Web **ontology** separates shared domain terminology (its schema layer, called a **TBox**) from instance data (**ABox**) while storing both inside the RDF graph ([Graphs, IRIs, and triples](rdf-graphs.md#graph-databases-ontologies-and-knowledge-graphs)). In [Querying and updating with SPARQL](sparql.md), tracing whether asciminib reaches the STAT5 pathway across `bio-kb.trig` and `bio:literature-feed` required a hand-written path alternating `bio:affects` and `owl:sameAs` edges. Encoding those class hierarchies, transitive properties, and classification rules once in RDFS and OWL 2 lets a reasoner supporting the required OWL 2 rules, such as OWL 2 RL, derive the same memberships directly from the graph. Lighter profiles such as RDFS and OWL 2 QL do not cover all OWL 2 constructs, including transitive property closure.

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

Relational databases follow the **Closed-World Assumption (CWA)**: if a row is absent from a drug-registry table, the database concludes that the compound has no registry reference and rejects a constraint requiring one.

RDFS and OWL 2 use the **Open-World Assumption (OWA)**: the absence of a triple means the fact is **unknown**, never that it is false. In the pharmacology knowledge base (`bio-kb.trig`), `bio:asciminib` has no `bio:registryRef` triple. Under OWA, an OWL axiom stating that every drug has at least one registry reference raises no error, because another curated graph might supply that reference tomorrow.

OWA guarantees **monotonicity**: adding new triples to a graph can produce additional entailments, and can reveal contradictions, while never invalidating a previously proven logical consequence. Monotonicity is what makes merging graphs from separate organizations safe.

### No Unique-Name Assumption (No-UNA)

Relational tables enforce the **Unique-Name Assumption (UNA)**: two distinct primary keys (`target_id = 12` and `target_id = 19`) always denote two distinct entities.

OWL 2 makes **no Unique-Name Assumption (No-UNA)**. Two different IRIs such as `bio:abl1-fusion` and `bio:bcr-abl` might name two separate proteins or the same fusion kinase from different catalogs. Until explicit assertions (`owl:sameAs`, `owl:differentFrom`) or logical axioms prove them equal or distinct, a reasoner leaves their identity open.

| Case | Closed-world (SQL) | Open-world (OWL 2) |
|---|---|---|
| Missing `bio:registryRef` on `bio:asciminib` | Treated as absent or false; required constraints fail immediately. | Treated as unknown (OWA); another feed can supply the fact later. |
| Two IRIs (`bio:abl1-fusion`, `bio:bcr-abl`) | Treated as two separate entities by primary key (UNA). | Identity stays open (No-UNA) until `owl:sameAs`, `owl:differentFrom`, or axioms decide it. |

No-UNA turns cross-database entity resolution into a native logical operation. When `bio:literature-feed` asserts `bio:abl1-fusion owl:sameAs bio:bcr-abl`, every fact about one IRI applies to the other without rewriting historical records or mutating upstream feeds.

See [Logic foundations](logic-foundations.md) for the formal definitions of interpretations, models, entailment, monotonicity, soundness, completeness, and decidability.

## TBox, RBox, and ABox

Ontology literature borrows three shorthand names from [Description Logic](https://arxiv.org/abs/1201.4089) (the formal logic behind [OWL 2](https://www.w3.org/TR/owl2-primer/), introduced below) to divide an ontological knowledge base into schema rules and instance facts, even though all three are serialized as RDF triples:

- **TBox (Terminological Box):** vocabulary and schema-level axioms defining classes and how categories relate (for example, stating that every `bio:OncogenicPathway` is a `bio:ClinicalPathway`).
- **RBox (Role Box):** schema-level axioms specifically about properties, such as declaring `bio:affects` transitive or composing a property chain. Many introductions group the RBox with the TBox.
- **ABox (Assertional Box):** instance-level assertions about concrete individuals (for example, `bio:stat5-pathway a bio:OncogenicPathway` and `bio:imatinib bio:affects bio:bcr-abl`).

Separating terminology from instance assertions allows ontology authors to verify and classify a TBox *before a single instance record exists*. If a class definition contradicts itself in the TBox, an automated classifier catches the design defect immediately, and multiple independent ABoxes can reuse one audited TBox.

## RDF Schema (RDFS)

**[RDF Schema (RDFS)](https://www.w3.org/TR/rdf-schema/)** is the lightweight vocabulary layer sitting directly above RDF. It adds four inference primitives to the triple model:

- **Class hierarchy (`rdfs:subClassOf`):** every instance of a narrower class is also an instance of every broader class (written $C \sqsubseteq D$, read "$C$ is a subclass of $D$").
- **Property hierarchy (`rdfs:subPropertyOf`):** every edge using a narrower predicate implies an edge using the broader predicate (written $P \sqsubseteq Q$, read "$P$ is a subproperty of $Q$").
- **Domain (`rdfs:domain`):** whenever a triple uses predicate $P$, its subject is inferred to belong to the declared domain class.
- **Range (`rdfs:range`):** whenever a triple uses predicate $P$, its object is inferred to belong to the declared range class (or datatype).

The RDFS TBox below groups biological target classes under shared parents, treats `bio:inhibits` edges as `bio:affects` links, and classifies their endpoints as bioactive and biological entities. Together with `bio-kb.trig`, it entails that the STAT5 pathway is both a `bio:ClinicalPathway` and a `bio:BiologicalEntity` without editing the dataset:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

bio:ClinicalPathway  rdfs:subClassOf bio:BiologicalEntity .
bio:OncogenicPathway rdfs:subClassOf bio:ClinicalPathway .
bio:ReceptorKinase   rdfs:subClassOf bio:BiologicalEntity .

bio:inhibits rdfs:subPropertyOf bio:affects .
bio:affects  rdfs:domain bio:BioactiveEntity ;
             rdfs:range  bio:BiologicalEntity .
```

### Domain and range as inference rules

Because RDFS uses open-world entailment, `rdfs:domain` and `rdfs:range` **infer types** instead of validating inputs.

Suppose a new triple asserts that `bio:compound-9` affects `bio:stat5-pathway` without assigning any class to the compound. RDFS never rejects the write; it entails that `bio:compound-9` belongs to `bio:BioactiveEntity`.

The same rule creates a subtle modeling hazard: overly narrow `rdfs:domain` declarations pollute graphs with unintended types whenever predicates are reused broadly across unrelated resources.

> **Check your intuition:** The pharmacology TBox declares `bio:affects rdfs:domain bio:BioactiveEntity`. If an import accidentally asserts that `bio:curator-oncology` affects `bio:stat5-pathway`, does RDFS reject the triple?

<details>
<summary>Reveal answer</summary>

No. Under open-world semantics, `rdfs:domain` is an inference rule instead of a write check, so RDFS entails `bio:curator-oncology a bio:BioactiveEntity` instead of raising an error.

</details>

### Expressivity limits

RDFS keeps its rule set small so closure computation stays fast, leaving several modeling requirements outside the language:

1. **Transitivity and inverse edges:** RDFS cannot state that `bio:affects` chains across multiple hops (connecting `bio:imatinib` to `bio:stat5-pathway`), nor that `bio:affectedBy` is its exact reverse.
2. **Multi-predicate property chains:** RDFS cannot compose two distinct predicates into one relationship, such as inferring that a drug affecting a target with an adverse event signal is `bio:flaggedBySignal` that event.
3. **Entity identity:** RDFS has no equality primitive (`owl:sameAs`) and no inequality primitive (`owl:differentFrom`), so `bio:abl1-fusion` and `bio:bcr-abl` remain disconnected nodes.
4. **Mutually exclusive classes and contradictions:** RDFS has no class negation or disjointness, so it cannot forbid overlap between `bio:NonOncologyAgent` and `bio:OncologyCandidate`. Outside datatype clashes under D-entailment (the semantics of recognized datatypes, including value equality and ill-typed literals, defined independently of RDFS), RDFS cannot express contradictions.
5. **Intensional class definitions:** RDFS supports only **extensional** membership (explicitly asserting instance types or inheriting up `rdfs:subClassOf`). It cannot define a class by logical conditions on its outgoing edges, such as "every bioactive entity that affects at least one clinical pathway."

## SKOS taxonomies vs. OWL classes

Before reaching for formal logic, teams often need controlled vocabularies for navigation, tagging, and multilingual search. **[SKOS](https://www.w3.org/TR/skos-reference/)** (Simple Knowledge Organization System) models informal **concept schemes** without imposing set-theoretic inheritance.

| Aspect | SKOS (`skos:Concept`) | OWL (`owl:Class`) |
|---|---|---|
| Primary purpose | Editorial navigation, tagging, synonyms, multilingual labels. | Formal logical definitions, classification, contradiction checks. |
| Hierarchy relation | `skos:broader` and `skos:narrower` (loose topic grouping). | `rdfs:subClassOf` (strict mathematical subset). |
| Instance link | Resources link via domain predicates like `dcterms:subject`. | Individuals belong to classes via `rdf:type`. |

Consider a biomedical literature taxonomy where `"Oncology"` is `skos:broader` than `"Biomarker screening"`. That link helps a search interface group related articles. Modeling the same pair with `rdfs:subClassOf` would be logically false, because a screening protocol is not a kind of oncology.

For pharmacology indexing, a SKOS concept scheme groups tyrosine kinase therapy (`bio:topic-kinase-therapy`) under a broader oncology topic (`bio:topic-oncology`) alongside search synonyms:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

bio:topic-kinase-therapy a skos:Concept ;
    skos:prefLabel "Tyrosine kinase therapy"@en ;
    skos:altLabel "TKI therapy"@en ;
    skos:broader bio:topic-oncology .
```

Use SKOS for editorial thesauri, facets, and synonym lists. Use OWL classes when every member of a subclass must strictly satisfy every logical axiom declared on its superclass.

Both layers coexist in one graph. [Ontology alignment](ontology-alignment.md) shows how SKOS mapping predicates, SSSOM records, and one-way OWL bridges connect independent vocabularies without triggering unintended equivalence entailments.

## OWL 2 and Description Logic

**OWL 2** (Web Ontology Language), introduced in the [W3C OWL 2 Primer](https://www.w3.org/TR/owl2-primer/) and defined in the [OWL 2 Structural Specification](https://www.w3.org/TR/owl2-syntax/) and [OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/), removes those RDFS limits by grounding vocabularies in **Description Logic (DL)**, a family of decidable fragments of first-order logic (meaning a reasoner is guaranteed to halt in finite time with a definite yes or no answer on every finite input).

Description Logic builds every axiom from three primitives: **classes** (unary predicates denoting sets of individuals, called *concepts*), **properties** (binary relations, called *roles*), and **individuals** (named entities).

### Extensional vs. intensional definitions

Manually tagging every drug with `bio:OncologyCandidate` is an **extensional** definition: membership is defined solely by listing instances one by one. Whenever a target or pathway annotation changes, manual tags go stale.

An **intensional** definition specifies the logical criteria that qualify an individual for class membership:

- **Necessary condition (`rdfs:subClassOf`, written $C \sqsubseteq E$):** every member of $C$ must satisfy expression $E$, though satisfying $E$ alone does not place an individual into $C$.
- **Necessary and sufficient condition (`owl:equivalentClass`, written $C \equiv E$):** an individual belongs to $C$ if and only if it satisfies $E$. A reasoner automatically classifies any matching individual (and any matching subclass) under $C$.

### Property characteristics and chains

OWL 2 enriches predicates (distinguishing **object properties** linking individuals from **datatype properties** linking individuals to literals) with algebraic axioms:

- **Transitivity (`owl:TransitiveProperty`):** if $P(x, y)$ and $P(y, z)$, then $P(x, z)$. Declaring `bio:affects` transitive closes multi-hop target-to-pathway chains automatically.
- **Inverse properties (`owl:inverseOf`, written $P^-$):** $P(x, y)$ implies $Q(y, x)$. Exposing `bio:affectedBy` as the inverse of `bio:affects` answers reverse-target lookups without storing duplicate edges.
- **Symmetry (`owl:SymmetricProperty`):** $P(x, y)$ implies $P(y, x)$ (useful for molecular interaction or co-expression links).
- **Functionality (`owl:FunctionalProperty`):** each subject has at most one value for $P$. Under No-UNA, linking $x$ to both $a$ and $b$ via a functional object property infers `a owl:sameAs b`. A contradiction arises only when axioms prove $a$ and $b$ distinct (via `owl:differentFrom`, disjoint classes, or distinct literal values on a functional datatype property).
- **Property chains (`owl:propertyChainAxiom`, written $P_1 \circ P_2 \sqsubseteq R$, where $\circ$ means "followed by"):** composes distinct predicates into one relation. Chaining `bio:affects` with `bio:hasSignal` into `bio:flaggedBySignal` propagates target safety signals upstream to every drug affecting that target.

### Existential vs. universal restrictions

Description Logic builds anonymous class expressions by restricting what an individual connects to along a property. Two quantifiers form the core of OWL 2 class expressions, and confusing them is the single most common modeling mistake in OWL:

- **Existential restriction ($\exists P.C$, `owl:someValuesFrom`):** denotes the set of all individuals having **at least one** $P$ edge pointing to an instance of $C$. Declaring $\exists \text{affects}.\text{ClinicalPathway}$ as a subclass of `bio:OncologyCandidate` captures every compound affecting at least one clinical pathway.
- **Universal restriction ($\forall P.C$, `owl:allValuesFrom`):** denotes the set of all individuals whose $P$ edges, **if any exist at all**, point **only** to instances of $C$.

Suppose `bio:VerifiedTarget` and `bio:UnverifiedTarget` are declared disjoint. Evaluating existential and universal restrictions across three candidate graphs shows how the Open-World Assumption separates them:

| Candidate graph | Asserted `bio:affects` edges | $\exists\,\text{affects}.\text{VerifiedTarget}$ | $\forall\,\text{affects}.\text{VerifiedTarget}$ |
|---|---|---|---|
| Compound A | Two edges to `VerifiedTarget` | Entailed (witness exists). | Unknown (an unseen edge may fail). |
| Compound B | One `VerifiedTarget`, one `UnverifiedTarget` | Entailed (witness exists). | Falsified (disjoint target violates $\forall$). |
| Compound C | Zero asserted edges | Unknown (no witness asserted). | Unknown (zero triples do not prove zero edges). |

Under the Open-World Assumption, universal and existential restrictions diverge on missing edges:

1. **Vacuous truth versus missing triples:** inside an interpretation where an individual has zero `bio:affects` edges, it satisfies $\forall \text{affects}.\text{VerifiedTarget}$ vacuously and fails $\exists \text{affects}.\text{VerifiedTarget}$.

   In an OWL graph, however, omitting `bio:affects` triples entails neither one, because other models can add unasserted target links. Entailing $\forall \text{affects}.\text{VerifiedTarget}$ requires axioms guaranteeing every target is verified, such as `rdfs:range`, a closure axiom, or max-0 cardinality on a simple (non-transitive) property. Applying a global `rdfs:range bio:VerifiedTarget` flips $\forall$ to entailed for Compounds A and C, while inferring Compound B's `UnverifiedTarget` is also verified and triggering a disjointness inconsistency.
2. **Propagation versus recognition:** asserting that $x$ belongs to $\forall P.C$ beside an edge $P(x, y)$ forces the reasoner to infer that $y$ belongs to $C$. Seeing two edges from $x$ along $P$ whose targets all belong to $C$ still does *not* prove $x$ satisfies $\forall P.C$ under OWA, because an unknown third edge might exist.

> **Check your intuition:** Consider an unannotated compound with no asserted `bio:affects` triples in an OWL graph. Does the ontology entail membership in $\forall \text{affects}.\text{VerifiedTarget}$, membership in $\exists \text{affects}.\text{VerifiedTarget}$, both, or neither?

<details>
<summary>Reveal answer</summary>

Neither. Under the Open-World Assumption, having no asserted triples rules out neither an unasserted unverified target (which falsifies $\forall$) nor the absence of any verified target (which falsifies $\exists$). Vacuous truth of $\forall \text{affects}.\text{VerifiedTarget}$ holds inside an interpretation known to have no successors, while in an OWL knowledge base the universal restriction is entailed when axioms guarantee every target is a `bio:VerifiedTarget` (such as `bio:affects rdfs:range bio:VerifiedTarget`), even if successors remain unknown.

</details>

### Boolean constructors, cardinality, and disjointness

OWL 2 combines named classes and restrictions using set-theoretic operators and counting constraints:

- **Intersection ($A \sqcap B$, `owl:intersectionOf`):** individuals belonging to both $A$ and $B$.
- **Union ($A \sqcup B$, `owl:unionOf`):** individuals belonging to $A$, $B$, or both.
- **Complement ($\neg A$, `owl:complementOf`):** every individual in the domain that does not belong to $A$.
- **Disjointness ($A \sqcap B \sqsubseteq \bot$, where $\bot$ is the empty class `owl:Nothing`, written `owl:disjointWith`):** declares that no individual can belong to both classes simultaneously. Asserting membership in both turns the ontology inconsistent.
- **Qualified cardinality (${\ge}\,n\,P.C$, ${\le}\,n\,P.C$, ${=}\,n\,P.C$):** constrains how many *distinct* instances of $C$ an individual relates to via a simple (non-transitive) property $P$ (such as defining a multi-kinase inhibitor via ${\ge}\,2\,\text{directTarget}.\text{KinaseTarget}$).

  Under No-UNA, proving ${\ge}\,2$ requires proving that two targets are distinct (via `owl:differentFrom` or disjoint classes), and ${\le}\,1$ merges two targets via `owl:sameAs` unless axioms prove them distinct.

### Pharmacology rules in OWL 2

Combining these axioms encodes the classification and safety-signal rules directly in RDF Turtle:

```turtle
PREFIX bio:  <https://bio.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Class hierarchy
bio:ClinicalPathway  rdfs:subClassOf bio:BiologicalEntity .
bio:OncogenicPathway rdfs:subClassOf bio:ClinicalPathway .
bio:ReceptorKinase   rdfs:subClassOf bio:BiologicalEntity .

# Property axioms: transitivity, inverses, and composition
bio:affects a owl:ObjectProperty , owl:TransitiveProperty .
bio:affectedBy a owl:ObjectProperty ;
    owl:inverseOf bio:affects .
bio:hasSignal a owl:ObjectProperty ;
    owl:inverseOf bio:reportedFor .
bio:flaggedBySignal a owl:ObjectProperty ;
    owl:propertyChainAxiom ( bio:affects bio:hasSignal ) .

# Sufficient condition via left-hand intersection and existential (valid in OWL 2 RL)
bio:OncologyCandidate a owl:Class .
[ a owl:Class ;
  owl:intersectionOf (
      bio:Drug
      [ a owl:Restriction ;
        owl:onProperty bio:affects ;
        owl:someValuesFrom bio:ClinicalPathway ]
  ) ]
    rdfs:subClassOf bio:OncologyCandidate .

# Mutual exclusion for contradiction detection
bio:NonOncologyAgent a owl:Class ;
    owl:disjointWith bio:OncologyCandidate .
```

Writing the candidate rule as a one-way subclass inclusion ($\text{Drug} \sqcap \exists \text{affects}.\text{ClinicalPathway} \sqsubseteq \text{OncologyCandidate}$) keeps the TBox inside the tractable OWL 2 RL profile (a restricted subset with polynomial-time data complexity for fixed rules and queries, covered in [Inference, profiles, and proofs](reasoning-and-proofs.md)). OWL 2 RL allows existential restrictions on the left-hand side of subclass axioms and forbids them on the right-hand side or inside `owl:equivalentClass`.

Nothing in these triples mentions `bio:asciminib` or `bio:imatinib` by name, yet together with `bio-kb.trig` and `bio:literature-feed` they entail every indirect oncology pathway link and flag conflicting `bio:NonOncologyAgent` tags. Combining this TBox with the dataset from [Graphs, IRIs, and triples](rdf-graphs.md) illustrates how formal ontologies feed model-theoretic entailment in [Logic foundations](logic-foundations.md) and automated derivation in [Inference, profiles, and proofs](reasoning-and-proofs.md).

## In Sparkles

Sparkles loads OWL 2 ontologies authored in Turtle, Functional-Style Syntax, Manchester Syntax, RDF/XML, and OBO alongside instance quads in the same dataset. Its browser [Ontology and schema workbench](../features/ui-ontology-workbench.md) edits OWL classes, Manchester class expressions, property chains, and SKOS concept schemes directly on live commits.

Continue to [Logic foundations](logic-foundations.md) to ground these axioms in model theory, entailment, soundness, completeness, and Description Logic complexity before turning to reasoner algorithms in [Inference, profiles, and proofs](reasoning-and-proofs.md).

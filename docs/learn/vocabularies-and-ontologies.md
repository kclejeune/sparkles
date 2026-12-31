---
description: Learn how RDFS, SKOS, and OWL 2 encode shared domain rules directly inside an RDF graph, covering open-world semantics, schema vs. instance layers, taxonomies, and logical class definitions.
---

# Vocabularies, RDFS, and OWL

An RDF graph stores assertions about individual entities, while the meaning of its classes and relationships stays implicit unless a shared vocabulary defines them formally. Without a machine-readable terminology layer, every downstream query duplicates domain classifications, subclass chains, and equivalence rules in application code, drifting out of sync as the taxonomy grows.

A Semantic Web **ontology** separates shared domain terminology (its schema layer, called a **TBox**) from instance data (**ABox**) while storing both inside the RDF graph ([Graphs, IRIs, and triples](rdf-graphs.md#graph-databases-ontologies-and-knowledge-graphs)).

In the shared Software Bill of Materials (SBOM) dataset (`sbom-kb.trig`), three shipped services (Gateway API, Billing Worker, and Auth Proxy) depend on shared libraries, where Gateway API reaches vulnerable library ASN.1 Parser through TLS Core, Billing Worker depends on ASN.1 Parser directly, and Auth Proxy depends on an older package alias (`sbom:libasn1-legacy`) that external named graph `sbom:advisory-feed` equates with ASN.1 Parser. In [Querying and updating with SPARQL](sparql.md), checking whether Auth Proxy reaches a security advisory required a hand-written path alternating dependency and alias edges before crossing `sbom:affectedBy`. Encoding those class hierarchies, transitive properties, and release-gate classification rules once in RDFS and OWL 2 lets a reasoner supporting the required OWL 2 rules, such as OWL 2 RL, derive the same memberships directly from the graph. Lighter profiles such as RDFS and OWL 2 QL do not cover all OWL 2 constructs, including transitive property closure.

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

Relational databases follow the **Closed-World Assumption (CWA)**: if a row is absent from a security-review table, the database concludes that the release artifact has no review ticket and rejects a constraint requiring one.

RDFS and OWL 2 use the **Open-World Assumption (OWA)**: the absence of a triple means the fact is **unknown**, never that it is false. In the software supply-chain knowledge base (`sbom-kb.trig`), release gates expect affected services to carry a security review ticket, while `sbom:auth-proxy` omits any `sbom:reviewTicket` triple. Under OWA, an OWL axiom stating that every affected artifact has at least one review ticket raises no error, because another security graph might supply that ticket tomorrow.

OWA guarantees **monotonicity**: adding new triples to a graph can produce additional entailments, and can reveal contradictions, while never invalidating a previously proven logical consequence. Monotonicity is what makes merging graphs from separate organizations safe.

### No Unique-Name Assumption (No-UNA)

Relational tables enforce the **Unique-Name Assumption (UNA)**: two distinct primary keys (`package_id = 12` and `package_id = 19`) always denote two distinct packages.

OWL 2 makes **no Unique-Name Assumption (No-UNA)**. Two different IRIs such as `sbom:libasn1-legacy` and `sbom:asn1-parser` might name two separate libraries or the same parser from different build manifests. Until explicit assertions (`owl:sameAs`, `owl:differentFrom`) or logical axioms prove them equal or distinct, a reasoner leaves their identity open.

| Case | Closed-world (SQL) | Open-world (OWL 2) |
|---|---|---|
| Missing `sbom:reviewTicket` on `sbom:auth-proxy` | Treated as absent or false; required constraints fail immediately. | Treated as unknown (OWA); another feed can supply the fact later. |
| Two IRIs (`sbom:libasn1-legacy`, `sbom:asn1-parser`) | Treated as two separate packages by primary key (UNA). | Identity stays open (No-UNA) until `owl:sameAs`, `owl:differentFrom`, or axioms decide it. |

No-UNA turns cross-inventory entity resolution into a native logical operation. When `sbom:advisory-feed` asserts `sbom:libasn1-legacy owl:sameAs sbom:asn1-parser`, every fact about one IRI applies to the other without rewriting historical SBOMs or mutating upstream feeds.

See [Logic foundations](logic-foundations.md) for the formal definitions of interpretations, models, entailment, monotonicity, soundness, completeness, and decidability.

## TBox, RBox, and ABox

Ontology literature borrows three shorthand names from [Description Logic](https://arxiv.org/abs/1201.4089) (the formal logic behind [OWL 2](https://www.w3.org/TR/owl2-primer/), introduced below) to divide an ontological knowledge base into schema rules and instance facts, even though all three are serialized as RDF triples:

- **TBox (Terminological Box):** vocabulary and schema-level axioms defining classes and how categories relate (for example, stating that every `sbom:CriticalVulnComponent` is a `sbom:VulnerableComponent`).
- **RBox (Role Box):** schema-level axioms specifically about properties, such as declaring `sbom:dependsOn` transitive or composing a property chain. Many introductions group the RBox with the TBox.
- **ABox (Assertional Box):** instance-level assertions about concrete individuals (for example, `sbom:asn1-parser a sbom:CriticalVulnComponent` and `sbom:gateway-api sbom:dependsOn sbom:tls-core`).

Separating terminology from instance assertions allows ontology authors to verify and classify a TBox *before a single instance record exists*. If a class definition contradicts itself in the TBox, an automated classifier catches the design defect immediately, and multiple independent ABoxes can reuse one audited TBox.

## RDF Schema (RDFS)

**[RDF Schema (RDFS)](https://www.w3.org/TR/rdf-schema/)** is the lightweight vocabulary layer sitting directly above RDF. It adds four inference primitives to the triple model:

- **Class hierarchy (`rdfs:subClassOf`):** every instance of a narrower class is also an instance of every broader class (written $C \sqsubseteq D$, read "$C$ is a subclass of $D$").
- **Property hierarchy (`rdfs:subPropertyOf`):** every edge using a narrower predicate implies an edge using the broader predicate (written $P \sqsubseteq Q$, read "$P$ is a subproperty of $Q$").
- **Domain (`rdfs:domain`):** whenever a triple uses predicate $P$, its subject is inferred to belong to the declared domain class.
- **Range (`rdfs:range`):** whenever a triple uses predicate $P$, its object is inferred to belong to the declared range class (or datatype).

The RDFS TBox below groups software component and advisory classes under shared parents, treats `sbom:runtimeDependsOn` edges as `sbom:dependsOn` links, and classifies their endpoints as software artifacts and components. Together with `sbom-kb.trig`, it entails that ASN.1 Parser is both a `sbom:VulnerableComponent` and a `sbom:SoftwareComponent` without editing the dataset:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

sbom:VulnerableComponent   rdfs:subClassOf sbom:SoftwareComponent .
sbom:CriticalVulnComponent rdfs:subClassOf sbom:VulnerableComponent .
sbom:UtilityLibrary        rdfs:subClassOf sbom:SoftwareComponent .
sbom:SecurityAdvisory      rdfs:subClassOf sbom:Advisory .

sbom:runtimeDependsOn rdfs:subPropertyOf sbom:dependsOn .
sbom:dependsOn        rdfs:domain sbom:SoftwareArtifact ;
                      rdfs:range  sbom:SoftwareComponent .
```

### Domain and range as inference rules

Because RDFS uses open-world entailment, `rdfs:domain` and `rdfs:range` **infer types** instead of validating inputs.

Suppose a new triple asserts that `sbom:pkg-9` depends on `sbom:asn1-parser` without assigning any class to the package. RDFS never rejects the write; it entails that `sbom:pkg-9` belongs to `sbom:SoftwareArtifact`.

The same rule creates a subtle modeling hazard: overly narrow `rdfs:domain` declarations pollute graphs with unintended types whenever predicates are reused broadly across unrelated resources.

> **Check your intuition:** The supply-chain TBox declares `sbom:dependsOn rdfs:domain sbom:SoftwareArtifact`. If an import accidentally asserts that `sbom:secops-team` depends on `sbom:asn1-parser`, does RDFS reject the triple?

<details>
<summary>Reveal answer</summary>

No. Under open-world semantics, `rdfs:domain` is an inference rule instead of a write check, so RDFS entails `sbom:secops-team a sbom:SoftwareArtifact` instead of raising an error.

</details>

### Expressivity limits

RDFS keeps its rule set small so closure computation stays fast, leaving several modeling requirements outside the language:

1. RDFS cannot state that `sbom:dependsOn` chains transitively across multiple hops (connecting `sbom:gateway-api` to `sbom:asn1-parser`), nor declare `sbom:dependedOnBy` as its exact inverse.
2. RDFS cannot compose two distinct predicates into one property chain, such as inferring that a release depending on a vulnerable component is `sbom:affectedBy` its advisory or `sbom:flaggedByNotice` its security notice.
3. RDFS leaves the `owl:sameAs` identity assertion uninterpreted, so it does not propagate facts between the aliases `sbom:libasn1-legacy` and `sbom:asn1-parser`. It also gives `owl:differentFrom` no special meaning.
4. RDFS provides no class negation or disjointness to forbid overlap between `sbom:VerifiedClean` and `sbom:AffectedArtifact`. Outside datatype clashes under D-entailment (the semantics of recognized datatypes, including value equality and ill-typed literals, defined independently of RDFS), RDFS cannot express contradictions.
5. Under [RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/), RDFS supports subclass, subproperty, domain, and range inference, yet cannot express the conjunction and qualified existential restriction needed to define a class such as every release artifact affected by at least one advisory.

## SKOS taxonomies vs. OWL classes

Before reaching for formal logic, teams often need controlled vocabularies for navigation, tagging, and multilingual search. **[SKOS](https://www.w3.org/TR/skos-reference/)** (Simple Knowledge Organization System) models informal **concept schemes** without imposing set-theoretic inheritance.

| Aspect | SKOS (`skos:Concept`) | OWL (`owl:Class`) |
|---|---|---|
| Primary purpose | Editorial navigation, tagging, synonyms, multilingual labels. | Formal logical definitions, classification, contradiction checks. |
| Hierarchy relation | `skos:broader` and `skos:narrower` (loose topic grouping). | `rdfs:subClassOf` (strict mathematical subset). |
| Instance link | Resources link via domain predicates like `dcterms:subject`. | Individuals belong to classes via `rdf:type`. |

Consider a security-documentation taxonomy where `"Supply chain security"` is `skos:broader` than `"License auditing"`. That link helps a search interface group related articles. Modeling the same pair with `rdfs:subClassOf` would be logically false, because a license audit is not a kind of supply chain security.

For SBOM catalog indexing, a SKOS concept scheme groups SBOM vulnerability triage (`sbom:topic-sbom-triage`) under a broader supply-chain security topic (`sbom:topic-supply-chain-security`) alongside search synonyms:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

sbom:topic-sbom-triage a skos:Concept ;
    skos:prefLabel "SBOM vulnerability triage"@en ;
    skos:altLabel "Dependency CVE triage"@en ;
    skos:broader sbom:topic-supply-chain-security .
```

Use SKOS for editorial thesauri, facets, and synonym lists. Use OWL classes when every member of a subclass must strictly satisfy every logical axiom declared on its superclass.

Both layers coexist in one graph. [Ontology alignment](ontology-alignment.md) shows how SKOS mapping predicates, SSSOM records, and one-way OWL bridges connect independent vocabularies without triggering unintended equivalence entailments.

## OWL 2 and Description Logic

**OWL 2** (Web Ontology Language), introduced in the [W3C OWL 2 Primer](https://www.w3.org/TR/owl2-primer/) and defined in the [OWL 2 Structural Specification](https://www.w3.org/TR/owl2-syntax/) and [OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/), removes those RDFS limits by grounding vocabularies in **Description Logic (DL)**, a family of decidable fragments of first-order logic (meaning a reasoner is guaranteed to halt in finite time with a definite yes or no answer on every finite input).

Description Logic builds every axiom from three primitives: **classes** (unary predicates denoting sets of individuals, called *concepts*), **properties** (binary relations, called *roles*), and **individuals** (named entities).

### Extensional vs. intensional definitions

Manually tagging every release artifact with `sbom:AffectedArtifact` is an **extensional** definition: membership is defined solely by listing instances one by one. Whenever a dependency edge or advisory annotation changes, manual tags go stale.

An **intensional** definition specifies the logical criteria that qualify an individual for class membership:

- **Necessary condition (`rdfs:subClassOf`, written $C \sqsubseteq E$):** every member of $C$ must satisfy expression $E$, though satisfying $E$ alone does not place an individual into $C$.
- **Necessary and sufficient condition (`owl:equivalentClass`, written $C \equiv E$):** an individual belongs to $C$ if and only if it satisfies $E$. A reasoner automatically classifies any matching individual (and any matching subclass) under $C$.

### Property characteristics and chains

OWL 2 enriches predicates (distinguishing **object properties** linking individuals from **datatype properties** linking individuals to literals) with algebraic axioms:

- **Transitivity (`owl:TransitiveProperty`):** if $P(x, y)$ and $P(y, z)$, then $P(x, z)$. Declaring `sbom:dependsOn` transitive closes multi-hop dependency chains automatically.
- **Inverse properties (`owl:inverseOf`, written $P^-$):** $P(x, y)$ implies $Q(y, x)$. Exposing `sbom:dependedOnBy` as the inverse of `sbom:dependsOn` answers reverse-dependency lookups without storing duplicate edges.
- **Symmetry (`owl:SymmetricProperty`):** $P(x, y)$ implies $P(y, x)$ (useful for peer-mirror or co-packaged component links).
- **Functionality (`owl:FunctionalProperty`):** each subject has at most one value for $P$. Under No-UNA, linking $x$ to both $a$ and $b$ via a functional object property infers `a owl:sameAs b`. A contradiction arises only when axioms prove $a$ and $b$ distinct (via `owl:differentFrom`, disjoint classes, or distinct literal values on a functional datatype property).
- **Property chains (`owl:propertyChainAxiom`, written $P_1 \circ P_2 \sqsubseteq R$, where $\circ$ means "followed by"):** composes distinct predicates into one relation. Chaining `sbom:dependsOn` with `sbom:affectedBy` propagates upstream advisories across dependencies, and an analogous chain propagates component security notices upstream to dependent releases via `sbom:flaggedByNotice`.

### Existential vs. universal restrictions

Description Logic builds anonymous class expressions by restricting what an individual connects to along a property. Two quantifiers form the core of OWL 2 class expressions, and confusing them is the single most common modeling mistake in OWL:

- **Existential restriction ($\exists P.C$, `owl:someValuesFrom`):** denotes the set of all individuals having **at least one** $P$ edge pointing to an instance of $C$. Declaring $\exists \text{affectedBy}.\text{Advisory}$ as part of a subclass condition for `sbom:AffectedArtifact` captures every release artifact exposed to at least one advisory.
- **Universal restriction ($\forall P.C$, `owl:allValuesFrom`):** denotes the set of all individuals whose $P$ edges, **if any exist at all**, point **only** to instances of $C$.

Suppose `sbom:VerifiedComponent` and `sbom:UnverifiedComponent` are declared disjoint. Evaluating existential and universal restrictions across three candidate graphs shows how the Open-World Assumption separates them:

| Candidate graph | Asserted `sbom:dependsOn` edges | $\exists\,\text{dependsOn}.\text{VerifiedComponent}$ | $\forall\,\text{dependsOn}.\text{VerifiedComponent}$ |
|---|---|---|---|
| Release A | Two edges to `VerifiedComponent` | Entailed (witness exists). | Unknown (an unseen edge may fail). |
| Release B | One `VerifiedComponent`, one `UnverifiedComponent` | Entailed (witness exists). | Falsified (disjoint component violates $\forall$). |
| Release C | Zero asserted edges | Unknown (no witness asserted). | Unknown (zero triples do not prove zero edges). |

Under the Open-World Assumption, universal and existential restrictions diverge on missing edges:

1. **Vacuous truth versus missing triples:** inside an interpretation where an individual has zero `sbom:dependsOn` edges, it satisfies $\forall \text{dependsOn}.\text{VerifiedComponent}$ vacuously and fails $\exists \text{dependsOn}.\text{VerifiedComponent}$.

   In an OWL graph, however, omitting `sbom:dependsOn` triples entails neither one, because other models can add unasserted dependency links. Entailing $\forall \text{dependsOn}.\text{VerifiedComponent}$ requires axioms guaranteeing every dependency is verified, such as `rdfs:range`, a closure axiom, or max-0 cardinality on a simple (non-transitive) property. Applying a global `rdfs:range sbom:VerifiedComponent` flips $\forall$ to entailed for Releases A and C, while inferring Release B's `UnverifiedComponent` is also verified and triggering a disjointness inconsistency.
2. **Propagation versus recognition:** asserting that $x$ belongs to $\forall P.C$ beside an edge $P(x, y)$ forces the reasoner to infer that $y$ belongs to $C$. Seeing two edges from $x$ along $P$ whose targets all belong to $C$ still does *not* prove $x$ satisfies $\forall P.C$ under OWA, because an unknown third edge might exist.

> **Check your intuition:** Consider an unannotated release with no asserted `sbom:dependsOn` triples in an OWL graph. Does the ontology entail membership in $\forall \text{dependsOn}.\text{VerifiedComponent}$, membership in $\exists \text{dependsOn}.\text{VerifiedComponent}$, both, or neither?

<details>
<summary>Reveal answer</summary>

Neither. Under the Open-World Assumption, having no asserted triples rules out neither an unasserted unverified dependency (which falsifies $\forall$) nor the absence of any verified dependency (which falsifies $\exists$). Vacuous truth of $\forall \text{dependsOn}.\text{VerifiedComponent}$ holds inside an interpretation known to have no successors, while in an OWL knowledge base the universal restriction is entailed when axioms guarantee every dependency is a `sbom:VerifiedComponent` (such as `sbom:dependsOn rdfs:range sbom:VerifiedComponent`), even if successors remain unknown.

</details>

### Boolean constructors, cardinality, and disjointness

OWL 2 combines named classes and restrictions using set-theoretic operators and counting constraints:

- **Intersection ($A \sqcap B$, `owl:intersectionOf`):** individuals belonging to both $A$ and $B$.
- **Union ($A \sqcup B$, `owl:unionOf`):** individuals belonging to $A$, $B$, or both.
- **Complement ($\neg A$, `owl:complementOf`):** every individual in the domain that does not belong to $A$.
- **Disjointness ($A \sqcap B \sqsubseteq \bot$, where $\bot$ is the empty class `owl:Nothing`, written `owl:disjointWith`):** declares that no individual can belong to both classes simultaneously. Asserting membership in both turns the ontology inconsistent.
- **Qualified cardinality (${\ge}\,n\,P.C$, ${\le}\,n\,P.C$, ${=}\,n\,P.C$):** constrains how many *distinct* instances of $C$ an individual relates to via a simple (non-transitive) property $P$ (such as defining a multi-library bundle via ${\ge}\,2\,\text{directDependency}.\text{Library}$).

  Under No-UNA, proving ${\ge}\,2$ requires proving that two libraries are distinct (via `owl:differentFrom` or disjoint classes), and ${\le}\,1$ merges two libraries via `owl:sameAs` unless axioms prove them distinct.

### Supply-chain rules in OWL 2

Combining these axioms encodes the vulnerability-exposure and security-notice rules directly in RDF Turtle:

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# Class hierarchy
sbom:VulnerableComponent   rdfs:subClassOf sbom:SoftwareComponent .
sbom:CriticalVulnComponent rdfs:subClassOf sbom:VulnerableComponent .
sbom:Library               rdfs:subClassOf sbom:SoftwareComponent .
sbom:UtilityLibrary        rdfs:subClassOf sbom:SoftwareComponent .
sbom:SecurityAdvisory      rdfs:subClassOf sbom:Advisory .

# Property axioms: transitivity, inverses, and composition
sbom:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
sbom:dependedOnBy a owl:ObjectProperty ;
    owl:inverseOf sbom:dependsOn .
sbom:affectedBy a owl:ObjectProperty ;
    owl:propertyChainAxiom ( sbom:dependsOn sbom:affectedBy ) .
sbom:hasNotice a owl:ObjectProperty ;
    owl:inverseOf sbom:reportedFor .
sbom:flaggedByNotice a owl:ObjectProperty ;
    owl:propertyChainAxiom ( sbom:dependsOn sbom:hasNotice ) .

# Sufficient condition via left-hand intersection and existential (valid in OWL 2 RL)
sbom:AffectedArtifact a owl:Class .
[ a owl:Class ;
  owl:intersectionOf (
      sbom:ReleaseArtifact
      [ a owl:Restriction ;
        owl:onProperty sbom:affectedBy ;
        owl:someValuesFrom sbom:Advisory ]
  ) ]
    rdfs:subClassOf sbom:AffectedArtifact .

# Mutual exclusion for contradiction detection
sbom:VerifiedClean a owl:Class ;
    owl:disjointWith sbom:AffectedArtifact .
```

Writing the exposure rule as a one-way subclass inclusion ($\text{ReleaseArtifact} \sqcap \exists \text{affectedBy}.\text{Advisory} \sqsubseteq \text{AffectedArtifact}$) keeps the TBox inside the tractable OWL 2 RL profile (a restricted subset with polynomial-time data complexity for fixed rules and queries, covered in [Inference, profiles, and proofs](reasoning-and-proofs.md)). OWL 2 RL allows existential restrictions on the left-hand side of subclass axioms and forbids them on the right-hand side or inside `owl:equivalentClass`.

Nothing in these triples mentions `sbom:auth-proxy` or `sbom:gateway-api` by name, yet together with `sbom-kb.trig` and `sbom:advisory-feed` they entail every indirect advisory exposure and flag conflicting `sbom:VerifiedClean` tags.

```mermaid
flowchart TD
    subgraph abox["ABox facts (sbom-kb.trig + sbom:advisory-feed)"]
        deps["Service dependency edges<br/>+ libasn1-legacy owl:sameAs asn1-parser"]
        adv["asn1-parser affectedBy adv-example-1"]
    end
    subgraph tbox["TBox and RBox rules (supply-chain ontology)"]
        chain["Transitive dependsOn<br/>+ dependsOn ∘ affectedBy ⊑ affectedBy"]
        rule["ReleaseArtifact ⊓ ∃affectedBy.Advisory<br/>⊑ AffectedArtifact"]
        disj["VerifiedClean ⊓ AffectedArtifact ⊑ ⊥"]
    end
    deps --> chain
    adv --> chain
    chain -->|"propagates advisory"| rule
    rule -->|"infers all 3 services"| out["Gateway API, Billing Worker,<br/>Auth Proxy a AffectedArtifact"]
    out --> disj
    disj -->|"flags stale tag"| clash["Contradiction if marked<br/>VerifiedClean"]
```

Combining this TBox with the dataset from [Graphs, IRIs, and triples](rdf-graphs.md) illustrates how formal ontologies feed model-theoretic entailment in [Logic foundations](logic-foundations.md) and automated derivation in [Inference, profiles, and proofs](reasoning-and-proofs.md).

## In Sparkles

Sparkles loads OWL 2 ontologies authored in Turtle, Functional-Style Syntax, Manchester Syntax, RDF/XML, and OBO alongside instance quads in the same dataset. Its browser [Ontology and schema workbench](../features/ui-ontology-workbench.md) edits OWL classes, Manchester class expressions, property chains, and SKOS concept schemes directly on live commits.

Continue to [Logic foundations](logic-foundations.md) to ground these axioms in model theory, entailment, soundness, completeness, and Description Logic complexity before turning to reasoner algorithms in [Inference, profiles, and proofs](reasoning-and-proofs.md).

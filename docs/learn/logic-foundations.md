---
description: Learn the formal logic behind RDF and OWL 2, covering model theory, interpretations, entailment vs. derivation, soundness, completeness, satisfiability, monotonicity, Description Logic syntax, and complexity regimes.
---

# Logic foundations

Formal ontologies behave differently from relational schemas and object-oriented type systems in ways that seem counterintuitive without their underlying logic. Missing assertions raise no error, a single contradiction between disjoint classes causes every logical statement to become entailed, and combining disjunctions, inverse roles, and cardinality restrictions can push classification from milliseconds into intractable search.

Model-theoretic logic explains those behaviors from first principles. Separating **syntax** (the axioms and triples written in a knowledge base) from **semantics** (the mathematical interpretations in which those axioms hold true) defines what a **reasoner** (software that computes implied facts, class hierarchies, and contradictions from data and ontology rules) may validly conclude, why open-world entailment stays monotonic under incomplete data, and where decidability and complexity boundaries sit.

The examples below reuse the shared Software Bill of Materials (SBOM) dataset (`sbom-kb.trig` from [Graphs, IRIs, and triples](rdf-graphs.md)) and its supply-chain ontology ([Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md)). In that scenario, shipped services (such as Gateway API, Billing Worker, and Auth Proxy) depend on shared libraries (such as vulnerable library ASN.1 Parser and its older package alias `sbom:libasn1-legacy`), an external advisory feed (`sbom:advisory-feed`) equates the alias, and release gates check security review tickets and mutually exclusive affected versus verified-clean classifications.

## Syntax, interpretations, and models

An ontology or RDF graph begins as **syntax**: finite strings of axioms and triples stored in a knowledge base $\mathcal{K}$. As raw text, symbols such as `sbom:CriticalVulnComponent`, `sbom:dependsOn`, and `sbom:asn1-parser` carry no built-in meaning.

In [Description Logic](https://arxiv.org/abs/1201.4089) (the formal logic underlying [OWL 2](https://www.w3.org/TR/owl2-primer/)), a knowledge base $\mathcal{K}$ groups its axioms into three conceptual parts, even when all three live together as RDF triples:

- **TBox (Terminological Box):** schema-level axioms defining classes and how categories relate, such as declaring every `sbom:CriticalVulnComponent` to be a `sbom:VulnerableComponent`.
- **RBox (Role Box):** schema-level axioms about properties (called *roles*), such as declaring `sbom:dependsOn` transitive or composing a property chain. Many introductions fold the RBox into the TBox.
- **ABox (Assertional Box):** instance-level facts asserting which concrete individuals belong to which classes or link to one another, such as `sbom:asn1-parser a sbom:CriticalVulnComponent`.

**Semantics** assigns precise meaning to those symbols through a mathematical **interpretation** $\mathcal{I} = (\Delta^{\mathcal{I}}, \cdot^{\mathcal{I}})$, defined in [W3C OWL 2 Direct Semantics](https://www.w3.org/TR/owl2-direct-semantics/). An interpretation pairs a **non-empty domain** of individual elements $\Delta^{\mathcal{I}}$ (kept disjoint from a separate datatype domain $\Delta_{\mathcal{D}}$ for literals) with an interpretation function $\cdot^{\mathcal{I}}$ that maps every symbol to a set, relation, or element:

$$
C^{\mathcal{I}} \subseteq \Delta^{\mathcal{I}}, \qquad
P^{\mathcal{I}} \subseteq \Delta^{\mathcal{I}} \times \Delta^{\mathcal{I}}, \qquad
a^{\mathcal{I}} \in \Delta^{\mathcal{I}}
$$

- **Classes:** each named class $C$ maps to a subset $C^{\mathcal{I}} \subseteq \Delta^{\mathcal{I}}$, with the universal class `owl:Thing` fixed to $\top^{\mathcal{I}} = \Delta^{\mathcal{I}}$ and the empty class `owl:Nothing` fixed to $\bot^{\mathcal{I}} = \emptyset$.
- **Properties:** each object property $P$ maps to a binary relation $P^{\mathcal{I}} \subseteq \Delta^{\mathcal{I}} \times \Delta^{\mathcal{I}}$ of ordered pairs, while each datatype property maps into $\Delta^{\mathcal{I}} \times \Delta_{\mathcal{D}}$.
- **Individuals:** each named individual $a$ maps to a domain element $a^{\mathcal{I}} \in \Delta^{\mathcal{I}}$. Under No-UNA, two distinct IRIs may map to the same element ($a^{\mathcal{I}} = b^{\mathcal{I}}$).

[W3C RDF 1.2 Semantics](https://www.w3.org/TR/rdf12-semantics/) follows the same structure over a non-empty universe of resources, mapping IRIs to resources and predicates to binary relation extensions.

An interpretation $\mathcal{I}$ **satisfies** an axiom $\alpha$, written $\mathcal{I} \models \alpha$ (read "$\mathcal{I}$ models $\alpha$"), when its sets and relations obey the axiom's condition:

- A subclass axiom $C \sqsubseteq D$ holds in $\mathcal{I}$ when $C^{\mathcal{I}} \subseteq D^{\mathcal{I}}$.
- A class assertion $C(a)$ (`a rdf:type C`) holds in $\mathcal{I}$ when $a^{\mathcal{I}} \in C^{\mathcal{I}}$.
- A property assertion $P(a, b)$ (`a P b`) holds in $\mathcal{I}$ when $(a^{\mathcal{I}}, b^{\mathcal{I}}) \in P^{\mathcal{I}}$.

An interpretation that satisfies every axiom in $\mathcal{K}$ simultaneously is a **model** of $\mathcal{K}$, written $\mathcal{I} \models \mathcal{K}$.

Consider a minimal knowledge base $\mathcal{K}$ drawn from `sbom-kb.trig` and the supply-chain TBox with two statements: `sbom:CriticalVulnComponent rdfs:subClassOf sbom:VulnerableComponent` and `sbom:asn1-parser a sbom:CriticalVulnComponent`. Three candidate interpretations show how satisfaction separates models from non-models:

- **Model $\mathcal{I}_1$:** sets $\text{asn1-parser}^{\mathcal{I}_1} = d_1$, $\text{CriticalVulnComponent}^{\mathcal{I}_1} = \{d_1\}$, and $\text{VulnerableComponent}^{\mathcal{I}_1} = \{d_1\}$. Both axioms hold.
- **Model $\mathcal{I}_2$:** keeps those assignments and adds an extra element $d_2$ so $\text{VulnerableComponent}^{\mathcal{I}_2} = \{d_1, d_2\}$. Both axioms still hold.
- **Non-model $\mathcal{I}_3$:** sets $\text{asn1-parser}^{\mathcal{I}_3} = d_1$, $\text{CriticalVulnComponent}^{\mathcal{I}_3} = \{d_1\}$, and $\text{VulnerableComponent}^{\mathcal{I}_3} = \emptyset$. This violates the subclass inclusion $\text{CriticalVulnComponent}^{\mathcal{I}_3} \subseteq \text{VulnerableComponent}^{\mathcal{I}_3}$.

![Two-panel diagram showing interpretations I1, I2, and I3 of K beside concentric interpretation sets illustrating entailment, monotonic model shrinking, and zero-model inconsistency](../images/learn-model-entailment.svg)

## Entailment vs. derivation

Model theory separates mathematical consequence from mechanical computation using two distinct turnstile symbols:

- **Entailment ($\mathcal{K} \models \alpha$):** semantic consequence. Knowledge base $\mathcal{K}$ entails $\alpha$ when $\alpha$ holds in **every** model of $\mathcal{K}$ (every interpretation $\mathcal{I}$ with $\mathcal{I} \models \mathcal{K}$ also satisfies $\mathcal{I} \models \alpha$). In the two-axiom example above, every model of $\mathcal{K}$ forces $\text{asn1-parser}^{\mathcal{I}} \in \text{CriticalVulnComponent}^{\mathcal{I}} \subseteq \text{VulnerableComponent}^{\mathcal{I}}$, so $\mathcal{K} \models \text{VulnerableComponent}(\text{asn1-parser})$.
- **Derivation ($\mathcal{K} \vdash \alpha$, read "$\mathcal{K}$ derives $\alpha$"):** syntactic output. A reasoner derives $\alpha$ from $\mathcal{K}$ when a finite sequence of inference rules or search steps produces $\alpha$ from the written axioms of $\mathcal{K}$.

Entailment quantifies over all possible interpretations (often infinitely many), independent of any algorithm. Derivation executes a concrete finite procedure that emits an inspectable proof.

This definition explains both open-world principles from [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) directly:

- **Open-World Assumption (OWA):** because `sbom-kb.trig` omits any `sbom:reviewTicket` triple for `sbom:auth-proxy`, $\mathcal{K}$ admits models where $\text{auth-proxy}^{\mathcal{I}}$ has an outgoing `sbom:reviewTicket` pair and models where it has none. Neither presence nor absence holds in every model, so $\mathcal{K}$ entails neither statement.
- **No Unique-Name Assumption (No-UNA):** before `sbom:advisory-feed` enters the graph, $\mathcal{K}$ admits models where $\text{libasn1-legacy}^{\mathcal{I}} = \text{asn1-parser}^{\mathcal{I}}$ and models where they map to distinct elements. Asserting `owl:sameAs` eliminates all models where they differ; asserting `owl:differentFrom` eliminates all models where they coincide.

> **Check your intuition:** The supply-chain knowledge base $\mathcal{K}$ contains `sbom:auth-proxy a sbom:ReleaseArtifact` and no `sbom:reviewTicket` triple for `sbom:auth-proxy`. Does $\mathcal{K}$ entail that `sbom:auth-proxy` has no review ticket?

<details>
<summary>Reveal answer</summary>

No. Entailment ($\mathcal{K} \models \alpha$) requires $\alpha$ to hold in every model of $\mathcal{K}$. Because $\mathcal{K}$ admits at least one model $\mathcal{I}_1$ where `sbom:auth-proxy` carries a review ticket and another model $\mathcal{I}_2$ where it does not, neither having a review ticket nor lacking one holds in all models.

</details>

## Satisfiability, consistency, and monotonicity

Counting how many models satisfy an ontology defines two health checks and governs what happens as new triples arrive.

### Satisfiability and consistency

Ontology diagnostics separate a broken class definition from a broken dataset:

- **Class satisfiability:** a class $C$ is **satisfiable** under $\mathcal{K}$ when at least one model $\mathcal{I}$ of $\mathcal{K}$ puts an element inside it ($C^{\mathcal{I}} \neq \emptyset$). When $C^{\mathcal{I}} = \emptyset$ in every model, $C$ is **unsatisfiable** ($C \equiv \bot$, equivalent to `owl:Nothing`). An unsatisfiable class signals a bug in the TBox yet leaves $\mathcal{K}$ consistent as long as no assertion or axiom (such as $\top \sqsubseteq \exists R.C$) forces an instance into $C$.
- **Consistency and logical explosion:** a knowledge base $\mathcal{K}$ is **consistent** when at least one model satisfies all its axioms simultaneously, and **inconsistent** when zero models exist. With zero models, the universal quantifier "in every model of $\mathcal{K}$" holds vacuously, so $\mathcal{K} \models \alpha$ becomes true for **every** statement $\alpha$. That collapse is called **logical explosion** (*ex falso quodlibet*).

For example, defining a class as a subclass of both disjoint classes `sbom:VerifiedClean` and `sbom:AffectedArtifact` makes that class unsatisfiable while keeping $\mathcal{K}$ consistent if no artifact is tagged with it. Once the reasoner derives `sbom:auth-proxy a sbom:AffectedArtifact`, asserting `sbom:auth-proxy a sbom:VerifiedClean` eliminates every remaining model and renders $\mathcal{K}$ inconsistent.

> **Check your intuition:** A TBox declares `sbom:VerifiedClean` and `sbom:AffectedArtifact` disjoint, and defines a new class `sbom:CleanAffectedArtifact` as a subclass of both. The ABox contains zero instances of `sbom:CleanAffectedArtifact`. Is the knowledge base consistent or inconsistent?

<details>
<summary>Reveal answer</summary>

Consistent, though `sbom:CleanAffectedArtifact` is unsatisfiable ($\equiv \bot$). Models still exist by assigning $\text{CleanAffectedArtifact}^{\mathcal{I}} = \emptyset$. The knowledge base turns inconsistent only if an assertion (or another axiom) forces at least one individual into that empty class.

</details>

### Monotonicity vs. non-monotonicity

An entailment relation is **monotonic** when adding new facts or axioms never invalidates or retracts a previously entailed conclusion:

$$
\mathcal{K} \models \alpha \quad \text{and} \quad \mathcal{K} \subseteq \mathcal{K}' \implies \mathcal{K}' \models \alpha
$$

Every model of the enlarged knowledge base $\mathcal{K}'$ also satisfies the smaller $\mathcal{K}$, so adding axioms only shrinks the set of models. Shrinking the model set can create new entailments or drop the count to zero (inconsistency), and can never introduce a counter-model to an earlier consequence.

Open-world RDFS and OWL 2 entailment are strictly monotonic, which lets independent teams merge graphs without invalidating existing proofs.

Closed-world checks are **non-monotonic** because adding one triple can reverse a prior result. In SHACL and ShEx ([Validation with SHACL and ShEx](validation-and-shapes.md)), adding a missing `sbom:reviewTicket` triple on `sbom:auth-proxy` flips a validation violation into a pass.

SQL `NOT EXISTS`, SPARQL `FILTER NOT EXISTS`, and SPARQL `MINUS` are also non-monotonic (while differing on disjoint variables, as [Querying and updating with SPARQL](sparql.md) explains).

## Soundness, completeness, and decidability

Reasoning algorithms are judged against model-theoretic entailment by three guarantees:

- **Soundness ($\mathcal{K} \vdash \alpha \implies \mathcal{K} \models \alpha$):** every conclusion the reasoner derives holds in all valid models, meaning zero false positives. Production reasoners treat soundness as mandatory.
- **Completeness ($\mathcal{K} \models \alpha \implies \mathcal{K} \vdash \alpha$):** every conclusion logically entailed by $\mathcal{K}$ can be derived by the reasoner, meaning zero missed truths. Rule engines encountering outside-profile axioms, or bounded classifiers hitting a time, width, or memory cap, preserve soundness while sacrificing completeness for predictable latency.
- **Decidability:** an algorithm is guaranteed to halt in finite time with the correct yes or no answer on every finite valid input.

To prevent silent mistakes, reasoners expose outside-profile warnings and completeness flags so callers never treat an incomplete run as proof of non-entailment or consistency.

Unrestricted First-Order Logic and OWL 2 Full ([W3C OWL 2 RDF-Based Semantics](https://www.w3.org/TR/owl2-rdf-based-semantics/)) are **undecidable**: no single algorithm can answer every entailment query in finite time. OWL 2 DL stays decidable by restricting axioms to the Description Logic $\mathcal{SROIQ}(\mathcal{D})$ ([Horrocks, Kutz, and Sattler, 2006](https://www.cs.ox.ac.uk/ian.horrocks/Publications/download/2006/HoKS06a.pdf)), where each letter names a logical feature (such as inverses, property chains, and qualified counting) and $(\mathcal{D})$ adds concrete datatypes.

OWL 2 DL enforces two global structural constraints to preserve decidability:

- **Regularity on property chains:** orders properties to forbid cyclic non-regular chain recursion.
- **Simple-role restrictions:** forbids transitive properties and property-chain superproperties inside cardinality, functional, inverse-functional, self, irreflexive, asymmetric, and property-disjointness axioms (a property inside a chain's body may still be simple).

## Description Logic syntax and constructors

[A Description Logic Primer](https://arxiv.org/abs/1201.4089) introduces a compact mathematical notation for OWL 2 axioms. Reading this shorthand makes ontology specifications, reasoner logs, and profile rules much easier to follow.

On the supply-chain dataset from [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md), the core classification and exposure axioms read directly in Description Logic notation:

- **Class inclusion:** $\text{CriticalVulnComponent} \sqsubseteq \text{VulnerableComponent}$ states that every critically vulnerable component is a vulnerable component.
- **Existential exposure rule:** $\text{ReleaseArtifact} \sqcap \exists \text{affectedBy}.\text{Advisory} \sqsubseteq \text{AffectedArtifact}$ classifies any release artifact affected by at least one advisory as an affected artifact.
- **Disjointness:** $\text{VerifiedClean} \sqcap \text{AffectedArtifact} \sqsubseteq \bot$ forbids any artifact from belonging to both classes.
- **Property chain (RBox):** $\text{dependsOn} \circ \text{affectedBy} \sqsubseteq \text{affectedBy}$ propagates vulnerability advisories upstream across dependencies.

Every Description Logic constructor maps to an OWL 2 keyword and a set-theoretic interpretation rule over $\mathcal{I} = (\Delta^{\mathcal{I}}, \cdot^{\mathcal{I}})$:

| Construct | DL syntax | OWL 2 keyword | Interpretation semantics |
|---|---|---|---|
| Top / bottom | $\top$, $\bot$ | `owl:Thing`, `owl:Nothing` | $\Delta^{\mathcal{I}}$, $\emptyset$ |
| Subclass | $C \sqsubseteq D$ | `rdfs:subClassOf` | $C^{\mathcal{I}} \subseteq D^{\mathcal{I}}$ |
| Equivalence | $C \equiv D$ | `owl:equivalentClass` | $C^{\mathcal{I}} = D^{\mathcal{I}}$ |
| Intersection | $C \sqcap D$ | `owl:intersectionOf` | $C^{\mathcal{I}} \cap D^{\mathcal{I}}$ |
| Union | $C \sqcup D$ | `owl:unionOf` | $C^{\mathcal{I}} \cup D^{\mathcal{I}}$ |
| Complement | $\neg C$ | `owl:complementOf` | $\Delta^{\mathcal{I}} \setminus C^{\mathcal{I}}$ |
| Existential | $\exists R.C$ | `owl:someValuesFrom` | $\{x \mid \exists y.\,(x,y) \in R^{\mathcal{I}} \land y \in C^{\mathcal{I}}\}$ |
| Universal | $\forall R.C$ | `owl:allValuesFrom` | $\{x \mid \forall y.\,(x,y) \in R^{\mathcal{I}} \implies y \in C^{\mathcal{I}}\}$ |
| Cardinality | ${\ge}\,n\,R.C$, ${\le}\,n\,R.C$ | `owl:minQualifiedCardinality`, `owl:maxQualifiedCardinality` | $\{x \mid \#\{y \in C^{\mathcal{I}} \mid (x,y) \in R^{\mathcal{I}}\} \ge n \text{ or } \le n\}$ |
| Inverse role | $R^-$ | `owl:inverseOf` | $\{(y,x) \mid (x,y) \in R^{\mathcal{I}}\}$ |
| Role chain | $R \circ S \sqsubseteq T$ | `owl:propertyChainAxiom` | $R^{\mathcal{I}} \circ S^{\mathcal{I}} \subseteq T^{\mathcal{I}}$ |

## Reasoning tasks and complexity regimes

Description Logic reasoners solve five core tasks over a knowledge base $\mathcal{K}$:

- **Consistency checking:** decides whether $\mathcal{K}$ has at least one model satisfying every TBox, RBox, and ABox axiom simultaneously.
- **Satisfiability checking:** tests whether a named class $C$ can contain at least one element in some model ($C^{\mathcal{I}} \neq \emptyset$).
- **Classification (TBox entailment):** computes the full inferred subsumption hierarchy ($C \sqsubseteq D$) and equivalence classes ($C \equiv D$) across all named classes, even when the ABox is empty.
- **Realization (ABox entailment):** computes the classes to which each individual belongs and answers queries over asserted plus inferred triples.
- **Justification and proof extraction:** isolates a **minimal justification** (an inclusion-minimal subset of asserted axioms that still entails a conclusion or contradiction, where removing any single axiom breaks the entailment) or emits a step-by-step derivation tree.

Computational complexity in knowledge representation is measured along two axes:

- **Data complexity:** holds the TBox ontology and query fixed and measures cost as the ABox grows to millions of triples.
- **Combined complexity:** measures cost as the TBox axioms, the ABox, and the query or expression being checked grow together.

RDFS, the three [W3C OWL 2 profiles](https://www.w3.org/TR/owl2-profiles/), and full OWL 2 DL fall into four complexity regimes:

- **$\text{AC}^0$ data complexity (OWL 2 QL):** for a fixed query and TBox, answering conjunctive queries runs in constant-depth, polynomial-size Boolean circuits as the ABox grows. A reasoner rewrites the query into a finite union of non-recursive queries evaluated directly over asserted triples without materialization.
- **$\text{PTIME}$ data complexity (RDFS and OWL 2 RL):** forward-chaining Datalog rules (declarative `if-then` rules applied repeatedly until no new triples appear, called a **fixpoint**) avoid generating fresh existential witnesses (anonymous individuals invented to satisfy existential axioms), though RL consequences can still reference named individuals introduced by ontology axioms such as `owl:hasValue` fillers. With the ontology fixed and no fresh witnesses invented, the derivable triples stay polynomially bounded by ABox size.
- **$\text{PTIME}$ combined complexity (OWL 2 EL):** deterministic **Horn completion rules** (inference rules with no `OR` branching on the right-hand side) propagate subsumptions and existential links monotonically over a polynomial number of class pairs.
- **$\text{N2ExpTime}$-complete combined complexity (full OWL 2 DL, $\mathcal{SROIQ}(\mathcal{D})$):** deciding consistency, class satisfiability, and class subsumption reaches non-deterministic doubly exponential time because four expressive constructs interact combinatorially:
  1. **Disjunction ($A \sqcup B$) and negation ($\neg A$) force case-splitting:** when an individual belongs to $A \sqcup B$, a **tableaux** reasoner (a search algorithm that builds a candidate model step by step from the axioms, branching on `OR` choices and backtracking on contradictions) must test separate candidate worlds. Stacking $k$ independent disjunctions spawns up to $2^k$ branches.
  2. **Cyclic existentials ($\exists$), universals ($\forall$), and inverses ($R^-$) trigger unbounded expansion and can force infinite models:** even when a cyclic existential has a finite model (such as every signed package having a build attestation signed by a key belonging to a signed package), naïve expansion invents fresh anonymous nodes forever without **blocking** rules that detect repeating label patterns. Combining existentials with inverses, universals, and functionality can further force every model to be infinite, so tableaux relies on blocking to represent infinite models finitely.
  3. **Qualified cardinality (${\ge}\,n\,R.C$, ${\le}\,n\,R.C$) and nominals (`owl:oneOf`) add combinatorial counting:** enforcing exact counts of distinct elements under No-UNA forces guessing which targets merge via `owl:sameAs` and which stay separate via `owl:differentFrom`.
  4. **Complex role inclusions ($R \circ S \sqsubseteq T$, `owl:propertyChainAxiom`) add the second exponential:** adding complex role inclusions to $\mathcal{SHOIQ}$ (which is $\text{NExpTime}$-complete) pushes $\mathcal{SROIQ}$ to $\text{N2ExpTime}$-complete (Kazakov, KR 2008) because chains interact with universals, inverses, and counting to encode doubly exponential structure.

Because $\text{N2ExpTime}$ is intractable on adversarial inputs, W3C standardized three tractable OWL 2 profiles (EL, QL, and RL) beside RDFS and full OWL 2 DL. Each profile drops the exact constructs that trigger intractability for its target workload.

![Expressivity lattice showing RDFS branching into OWL 2 QL, RL, and EL before converging into OWL 2 DL below the decidability ceiling of OWL 2 Full](../images/learn-owl-complexity-lattice.svg)

Applied to the running supply-chain knowledge base, model theory explains each concrete outcome. Missing `sbom:reviewTicket` triples raise no contradiction because models exist both with and without them under OWA. Tagging `sbom:auth-proxy` as `sbom:VerifiedClean` beside `sbom:AffectedArtifact` eliminates every model and triggers logical explosion. Keeping release-gate rules inside tractable Horn or rule fragments avoids exponential tableaux branching.

## In Sparkles

Sparkles enforces soundness across its rule engine and native Rust OWL 2 classifier, surfacing outside-profile warnings and completeness flags (`complete` and `completeForTaken`) whenever an axiom falls outside the selected profile or a bounded DL run hits a resource limit. Pass `--strict` to `graph reason classify` when incomplete runs must fail closed instead of returning partial taxonomies. See [Reasoning and rules](../features/reasoning-and-rules.md) and [OWL 2 classification](../features/owl-classification.md).

Continue to [Inference, profiles, and proofs](reasoning-and-proofs.md) to see how RDFS, OWL 2 EL, QL, RL, and DL reasoners execute these logic foundations on real ontologies and datasets, how modern classifiers beat worst-case complexity, and how derivation trees and minimal justifications audit every conclusion.

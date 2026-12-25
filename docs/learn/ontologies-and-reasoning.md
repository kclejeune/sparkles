---
description: Turn domain policy into OWL axioms, derive facts with formal proofs, catch contradictory agent writes, contrast open-world reasoning with closed-world SHACL validation, and choose among RDFS, OWL 2 profiles, and SWRL.
---

# Ontologies and reasoning

The cross-graph query on the [previous page](sparql.md#querying-across-named-graphs-and-annotations)
hard-coded two domain rules inside one path expression: dependencies are transitive (`+`),
and `owl:sameAs` links work in both directions. Repeating those rules in every query breaks
as soon as another tool omits a branch or security policy adds a new store class.

An **ontology** encodes domain rules once as RDF triples beside the data. A reasoner
computes the consequences uniformly for every query and flags contradictions before an agent
acts on conflicting beliefs.

## Vocabulary, axiom, ontology, and reasoner

- **Vocabulary:** an agreed set of named classes and predicates, such as `ops:Service` and
  `ops:dependsOn`. Public vocabularies like [SKOS](https://www.w3.org/TR/skos-reference/)
  and [PROV-O](https://www.w3.org/TR/prov-o/) standardize reuse across teams.
- **Axiom:** a formal logical statement holding across the domain, such as transitivity on
  `ops:dependsOn` or disjointness between auto-deploy and human-approval classes.
- **Ontology:** a vocabulary paired with its axioms.
- **Reasoner:** a deterministic inference engine that derives conclusions entailed by
  axioms and data for its supported profile. Every derived triple carries a verifiable proof
  to explicit inputs, and OWL classifiers report whether coverage is complete or partial.

## Turning deployment policy into derived facts and proofs

Facts split across the default catalog and live telemetry combine under OWL 2 RL rules to
derive a deployment approval requirement and catch a conflicting agent write.

```mermaid
flowchart TD
    subgraph asserted["Asserted facts across graphs"]
        rw["ops:refund-worker"] -->|"ops:dependsOn (default)"| pg["ops:payments-gateway"]
        pg -->|"owl:sameAs (telemetry)"| ba["ops:billing-api"]
        ba -->|"ops:dependsOn (default)"| ld["ops:ledger-db"]
        ld -->|"rdf:type"| pii["ops:PiiStore"]
        pii -->|"rdfs:subClassOf"| ss["ops:SensitiveStore"]
    end
    subgraph inferred["Derived by OWL 2 RL rules"]
        step1["eq-rep-o: refund-worker dependsOn billing-api"]
        step2["prp-trp: refund-worker dependsOn ledger-db"]
        step3["cax-sco: ledger-db a SensitiveStore"]
        req["cls-svf1 + cax-sco: refund-worker a RequiresHumanApproval"]
        step1 --> step2 --> req
        step3 --> req
    end
    pg -.-> step1
    ba -.-> step1
    ld -.-> step2
    pii -.-> step3
    ss -.-> step3
    agent["Agent write: ops:refund-worker a ops:AutoDeployEligible"] --> conflict["cax-dw disjointness conflict (exit 1)"]
    req --> conflict
```

Every derived step follows mechanically from six standard OWL and RDFS constructs written as
ordinary Turtle triples:

- **`owl:ObjectProperty`:** declares a predicate linking two resources.
- **`owl:TransitiveProperty`:** states that `x -> y` and `y -> z` entail `x -> z`.
- **`owl:Class` and `rdfs:subClassOf`:** declare classes and subset inheritance.
- **`owl:Restriction` (`owl:onProperty`, `owl:someValuesFrom`):** defines the class of
  resources having at least one edge along a property to a member of a target class.
- **`owl:disjointWith`:** states that two classes share no members; asserting both on one
  resource creates a logical contradiction.

Write `ops-policy.ttl`, load it alongside `ops-memory.trig` from
[RDF graphs](rdf-graphs.md#named-graphs-and-loading-the-operations-memory) into `./ops-rules`,
and materialize inferences across both the default graph and `ops:telemetry-feed`:

```sh
cat > ops-policy.ttl <<'TTL'
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# A dependency of a dependency is still a dependency.
ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .

ops:SensitiveStore a owl:Class .
ops:PiiStore a owl:Class ; rdfs:subClassOf ops:SensitiveStore .

# Anything that depends on a sensitive store requires human approval to deploy.
ops:RequiresHumanApproval a owl:Class .
[ a owl:Restriction ;
  owl:onProperty ops:dependsOn ;
  owl:someValuesFrom ops:SensitiveStore ] rdfs:subClassOf ops:RequiresHumanApproval .

# No service can both require human approval and be eligible for auto-deploy.
ops:AutoDeployEligible a owl:Class ; owl:disjointWith ops:RequiresHumanApproval .
TTL
sparkles load --create --loc ./ops-rules ops-memory.trig ops-policy.ttl
sparkles infer run --loc ./ops-rules --profile owl-rl \
  --data-graph default --data-graph https://ops.example/telemetry-feed
```

The compliance query now needs no property path and no manual alias traversal:

```sh
sparkles query --loc ./ops-rules \
  'SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service'
```

Sparkles returns four resources that no source tagged directly: `ops:billing-api`,
`ops:checkout`, `ops:payments-gateway`, and `ops:refund-worker`.

Inspect the exact cross-graph proof for `ops:refund-worker`:

```sh
sparkles infer --loc ./ops-rules --why 'ops:refund-worker a ops:RequiresHumanApproval'
```

```text
derivation 1 of 1 (depth 4, from commit 2):
  ops:refund-worker a ops:RequiresHumanApproval    derived by cax-sco (owl-rl, OWL 2 RL cax-sco)
    _:b2 rdfs:subClassOf ops:RequiresHumanApproval    asserted in graph default
    ops:refund-worker a _:b2    derived by cls-svf1 (owl-rl, OWL 2 RL cls-svf1)
      _:b2 owl:someValuesFrom ops:SensitiveStore    asserted in graph default
      _:b2 owl:onProperty ops:dependsOn    asserted in graph default
      ops:ledger-db a ops:SensitiveStore    derived by cax-sco (owl-rl, OWL 2 RL cax-sco)
        ops:PiiStore rdfs:subClassOf ops:SensitiveStore    asserted in graph default
        ops:ledger-db a ops:PiiStore    asserted in graph default
      ops:refund-worker ops:dependsOn ops:ledger-db    derived by prp-trp (owl-rl, OWL 2 RL prp-trp)
        ops:dependsOn a owl:TransitiveProperty    asserted in graph default
        ops:refund-worker ops:dependsOn ops:billing-api    derived by eq-rep-o (owl-rl, OWL 2 RL eq-rep-o)
          ops:payments-gateway owl:sameAs ops:billing-api    asserted in graph https://ops.example/telemetry-feed
          ops:refund-worker ops:dependsOn ops:payments-gateway    asserted in graph default
        ops:billing-api ops:dependsOn ops:ledger-db    asserted in graph default
```

Reading bottom to top, each rule points back to its source graph:

- **`eq-rep-o`:** resolves the alias from `ops:telemetry-feed`.
- **`prp-trp`:** chains transitivity to `ops:ledger-db`.
- **`cax-sco` and `cls-svf1`:** promote `ops:PiiStore` to `ops:SensitiveStore` and apply the
  policy restriction.

The proof identifies the source triple or axiom to edit if the conclusion is disputed.

## Catching a contradiction before an agent acts

Suppose an agent reads an outdated ticket and marks `ops:refund-worker` as eligible for
automatic deployment:

```sh
sparkles update --loc ./ops-rules 'INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }'
sparkles infer run --loc ./ops-rules --profile owl-rl --check
```

The statement is valid RDF, so parsers accept it. Because `sparkles infer run` retains the
input graphs recorded earlier, it updates inferences incrementally and flags the
disjoint-class conflict:

```text
cax-dw         ops:refund-worker is an instance of the disjoint classes ops:AutoDeployEligible and ops:RequiresHumanApproval (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

The command exits with status `1`, giving a CI gate or agent workflow a hard stop before
deployment runs. These diagnostics cover 19 OWL 2 RL inconsistency checks over derived
facts; full consistency checking over richer axioms lives in
[OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification).

## Open-world reasoning and closed-world validation

The reasoner did not complain that `ops:refund-worker` has no `ops:runbook` or that
`ops:status-page` lacks a PII link. Reasoning and validation enforce opposite assumptions
about missing data.

### Open-world and closed-world assumptions

OWL uses the **open-world assumption (OWA)**: an absent triple means *unknown*, never
*false*. Another feed might later supply a runbook or a PII edge, so missing triples are
incomplete knowledge, not errors.

Operational checks also require the **closed-world assumption (CWA)** to confirm that
required fields exist in the current snapshot before paging an engineer or publishing a
catalog.

- **RDFS and OWL reasoning:** derives what logically follows from facts and axioms, treating
  missing values as unknown and producing inferred triples or contradictions.
- **SHACL and ShEx validation:** checks whether the current data satisfies a structural
  contract, reporting each failing focus node and, when a constraint specifies one, the
  failing path.

### Validating completeness with SHACL

**SHACL** (Shapes Constraint Language) stores closed-world contracts as RDF shapes. Each
`sh:NodeShape` targets a class via `sh:targetClass` and constrains properties with
cardinality and node-kind rules:

```sh
cat > ops-shapes.ttl <<'TTL'
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh:   <http://www.w3.org/ns/shacl#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:ServiceShape a sh:NodeShape ;
    sh:targetClass ops:Service ;
    sh:property [ sh:path rdfs:label ; sh:minCount 1 ; sh:uniqueLang true ] ;
    sh:property [ sh:path ops:owner ; sh:minCount 1 ; sh:maxCount 1 ] ;
    sh:property [ sh:path ops:runbook ; sh:minCount 1 ; sh:maxCount 1 ;
                  sh:nodeKind sh:IRI ;
                  sh:message "Every service needs exactly one runbook IRI." ] .
TTL
sparkles shacl validate --loc ./ops-rules --shapes ops-shapes.ttl --format text
```

Sparkles exits with status `1` and reports the missing field:

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent focus=<https://ops.example/refund-worker> path=<https://ops.example/runbook> shape=_:... : Every service needs exactly one runbook IRI.
```

Running reasoning before validation lets SHACL shapes check inferred class memberships
alongside asserted triples. **ShEx** (Shape Expressions, a W3C Community Group
specification) expresses similar contracts in a compact grammar, while SHACL (a W3C
Recommendation) lives directly as RDF triples. Sparkles enforces either language as a
[write-time validation guard](../reasoning/validation.md#write-time-validation) that blocks
non-conforming commits before they land.

## Reasoning profiles and rules

Richer logic costs more time and memory to decide. W3C standardized RDFS, three **OWL 2
profiles** (RL, EL, QL), and full **OWL 2 DL**, alongside the **SWRL** W3C Member
Submission. Each OWL 2 profile guarantees polynomial-time complexity for its targeted tasks
(conjunctive query answering remains NP-complete in query complexity across all three).

### RDFS

RDFS covers `rdfs:subClassOf`, `rdfs:subPropertyOf`, `rdfs:domain`, and `rdfs:range`. It
fits workloads that need taxonomy inheritance without transitivity, identity aliases,
existential restrictions, or disjointness.

### OWL 2 RL (Rule Language)

OWL 2 RL targets large instance graphs where derived facts are materialized for fast SPARQL
queries. It covers transitivity, `owl:sameAs`, inverse properties, disjointness checks, and
existential restrictions on the left-hand side of subclass axioms, as used in
`ops-policy.ttl`. Entailment runs in polynomial time in ontology and data size, and is
complete for ground facts under the OWL 2 RL/RDF syntactic conditions. The profile omits
existential conclusions that invent unnamed individuals. RDFS or OWL 2 RL is the standard
starting point for application and agent-memory graphs.

### OWL 2 EL (Existential Language)

OWL 2 EL targets ontologies with tens or hundreds of thousands of classes, such as medical
and engineering taxonomies. It guarantees polynomial-time classification and consistency
checking with existential restrictions on both sides of subclass and equivalence axioms plus
property chains, while omitting inverse properties, class unions, negation, and general
cardinality. For axioms outside EL, Sparkles reports
[partial or incomplete coverage](../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks).

While RL reasoned over running service instances above, EL classifies **class definitions**
before any instance exists:

```sh
cat > ops-classes.ttl <<'TTL'
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
ops:SensitiveStore a owl:Class .
ops:PiiStore a owl:Class ; rdfs:subClassOf ops:SensitiveStore .

# Every billing service depends on some PII store.
ops:BillingService a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:PiiStore ] .

# Every checkout service depends on some billing service.
ops:CheckoutService a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:BillingService ] .

ops:RequiresHumanApproval a owl:Class ; owl:equivalentClass
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:SensitiveStore ] .
TTL
sparkles ontology classify ops-classes.ttl --el-only
```

The output includes `SubClassOf(ops:CheckoutService ops:RequiresHumanApproval)`, derived
purely from definitions. Computing the full inferred class hierarchy is called
**classification**.

### OWL 2 QL (Query Language)

OWL 2 QL targets read-heavy stores that keep instance data unmaterialized and answer
schema-aware queries by **rewriting** each incoming SPARQL query against lightweight axioms,
achieving polynomial data complexity. It covers basic right-hand existential claims while
omitting transitivity, property chains, and counting.

### OWL 2 DL (Description Logic)

OWL 2 DL is the full decidable description logic for ontologies needing class unions
(`owl:unionOf`), complements (`owl:complementOf`), or exact cardinality restrictions.
Expressiveness trades away polynomial worst-case bounds, and Sparkles's DL classifier
reports completeness with its inferred hierarchy.

### DL-safe SWRL (Semantic Web Rule Language)

SWRL expresses if-then rules comparing literal values on the same entity, such as freezing
deployments when an observed error rate exceeds its error budget:

```text
errorRate(?s, ?r) ∧ errorBudget(?s, ?b) ∧ swrlb:greaterThan(?r, ?b) → FreezeDeploy(?s)
```

Sparkles evaluates [DL-safe SWRL rules](../reasoning/README.md#dl-safe-swrl-rules) alongside
OWL 2 RL. **DL-safe** restricts individual variables (`?s`) to named individuals in the
graph while data variables (`?r`, `?b`) bind literal values, keeping evaluation decidable.

## Agent guardrails

Formal semantics gives autonomous agents deterministic checks independent of prompt memory:

1. **Stage edits on a branch:** write proposed facts or policy changes to an isolated
   [branch](../storage/versioning.md#branches-and-merges) through the
   [MCP server](../ai/README.md#mcp-server) or CLI without affecting live readers.
2. **Enforce closed-world contracts:** run a
   [SHACL or ShEx write guard](../reasoning/validation.md#choosing-a-validation-layer) to
   return structured violation reports the agent can repair.
3. **Inspect consequences before merging:** run `--check`, inspect proofs with `--why`,
   generate an
   [entailment diff](../reasoning/README.md#explanations-entailment-diffs-and-justifications),
   or compare asserted and inferred class trees in the
   [ontology workbench](../visualization/ontology-workbench.md).
4. **Publish atomically:** merge data, axioms, and RDF-stored shapes as one auditable
   revision. Branch-local validation settings and copied guard shapes do not merge across
   branches; the target branch's configured guard checks the merged state before commit.

## Further reading

- [Reasoning and validation](../reasoning/README.md) covers materialization, incremental
  maintenance, [choosing a reasoning mode](../reasoning/README.md#choosing-a-reasoning-mode),
  explanations, entailment diffs, and DL-safe SWRL rules.
- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) details
  the EL and DL classifiers, DL queries, and completeness reporting.
- [SHACL, ShEx, and write guards](../reasoning/validation.md) covers validation reports,
  [write-time validation](../reasoning/validation.md#write-time-validation), and
  [drafting shapes](../reasoning/validation.md#schema-discovery-and-drafted-shapes) from
  existing graphs.
- The [ontology workbench](../visualization/ontology-workbench.md) edits OWL classes, SKOS
  thesauri, and SHACL shapes in the browser with live classification.
- The [museum ontology and validation tutorial](../examples/museum/ontology-and-validation.md)
  walks through tracing an unintended `owl:sameAs` inference from a branch preview to a
  corrected merge.

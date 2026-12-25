---
description: Turn domain policy into OWL axioms, derive facts with formal proofs, catch contradictory agent writes, contrast open-world reasoning with closed-world SHACL validation, and choose among RDFS, OWL 2 profiles, and SWRL.
---

# Ontologies and reasoning

Look back at the cross-graph query on the [previous page](sparql.md#querying-across-named-graphs-and-annotations).
To discover that `ops:refund-worker` touches customer PII, the query had to hard-code two
pieces of domain knowledge inside the path expression: dependencies are transitive (`+`),
and `owl:sameAs` aliases work in both directions (`owl:sameAs|^owl:sameAs`).

Hand-coding those rules into every query fails as soon as a second tool, dashboard, or
agent queries the store and forgets one branch of the path, or when security policy adds a
new regulated store class. An **ontology** writes those domain rules once, as RDF triples
stored beside the data, so a reasoner computes the consequences uniformly for every query
and catches contradictions before an agent acts on conflicting beliefs.

## Vocabulary, axiom, ontology, and reasoner

Four terms anchor the reasoning layer of the Semantic Web:

- A **vocabulary** is an agreed collection of named classes and predicates, such as
  `ops:Service`, `ops:PiiStore`, and `ops:dependsOn`. Public vocabularies like
  [SKOS](https://www.w3.org/TR/skos-reference/) and [PROV-O](https://www.w3.org/TR/prov-o/)
  promote reuse across teams.
- An **axiom** is a formal logical statement that holds everywhere in the domain, such as
  "`ops:dependsOn` is transitive", "every `ops:PiiStore` is an `ops:SensitiveStore`", or
  "nothing can be both `ops:AutoDeployEligible` and `ops:RequiresHumanApproval`".
- An **ontology** is a vocabulary paired with its axioms.
- A **reasoner** is a deterministic inference engine that derives conclusions entailed by
  the axioms and data for its supported profile and reasoning tasks. A reasoner does not
  guess; every derived triple has a verifiable proof back to explicit axioms and asserted
  facts, and OWL classifiers report whether a result is complete or partial for the input
  ontology.

## Turning deployment policy into derived facts and proofs

The policy ontology below uses six standard OWL and RDFS constructs, all written as plain
Turtle triples:

- **`owl:ObjectProperty`** declares that a predicate links two resources (as opposed to a
  resource and a scalar literal).
- **`owl:TransitiveProperty`** states that if `x` relates to `y` and `y` relates to `z`,
  then `x` relates to `z`.
- **`owl:Class`** declares a named class of resources.
- **`rdfs:subClassOf`** states that every instance of the left-hand class is also an
  instance of the right-hand class.
- **`owl:Restriction`** with **`owl:onProperty`** and **`owl:someValuesFrom`** defines an
  anonymous class consisting of every resource that has at least one edge along the named
  property to a member of the target class.
- **`owl:disjointWith`** states that two classes share no members; asserting that one
  resource belongs to both produces a logical contradiction.

Write `ops-policy.ttl`, load it alongside `ops-memory.trig` from
[RDF graphs](rdf-graphs.md#named-graphs-and-loading-the-operations-memory) into a fresh
database `./ops-rules`, and materialize inferences across both the default catalog and the
live telemetry feed:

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

Now the compliance question needs no property path and no manual alias traversal:

```sh
sparkles query --loc ./ops-rules \
  'SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service'
```

Sparkles returns four resources that nobody explicitly tagged with
`ops:RequiresHumanApproval`: `ops:billing-api`, `ops:checkout`, `ops:payments-gateway`, and
`ops:refund-worker`.

Asking why `ops:refund-worker` requires human approval prints the exact derivation tree
across both graphs:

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

Read from bottom to top, the proof is completely auditable: `eq-rep-o` merges the
`owl:sameAs` alias from `ops:telemetry-feed`, `prp-trp` chains the transitive dependency to
`ops:ledger-db`, `cax-sco` promotes `ops:PiiStore` to `ops:SensitiveStore`, and `cls-svf1`
fires the existential restriction. If an engineer disputes the conclusion, the proof points
to the exact axiom or source triple to fix.

## Catching a contradiction before an agent acts

Suppose a deployment agent reads an outdated ticket calling `ops:refund-worker` a low-risk
worker and records it as eligible for automatic deployment:

```sh
sparkles update --loc ./ops-rules 'INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }'
sparkles infer run --loc ./ops-rules --profile owl-rl --check
```

The statement is syntactically valid RDF using real classes and a real service, so parsers
accept it. Because `sparkles infer run` remembers the input graphs recorded in the previous
run, it updates inferences incrementally and immediately flags the disjoint-class conflict:

```text
cax-dw         ops:refund-worker is an instance of the disjoint classes ops:AutoDeployEligible and ops:RequiresHumanApproval (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

The command exits with status `1`, giving a CI gate, script, or agent workflow a hard stop
before an automated deployment proceeds. These diagnostics test 19 OWL 2 RL inconsistency
patterns over derived facts; for full consistency checking over richer class axioms, see
[OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification).

## Open-world reasoning vs closed-world validation

Notice what the reasoner did **not** complain about: `ops:refund-worker` has no
`ops:runbook`, and `ops:status-page` has no recorded PII dependency.

OWL operates under the **open-world assumption (OWA)**. In an open world, an absent triple
means *unknown*, not *false*. Because another repository or telemetry stream might later
supply `ops:refund-worker`'s runbook, OWL treats the missing edge as normal incomplete
knowledge rather than an error. Similarly, the absence of a PII link on `ops:status-page`
does not entail that `ops:status-page` is proven PII-free.

Operational pipelines also need the opposite guarantee: the **closed-world assumption
(CWA)**. Before paging an engineer or rendering a service catalog page, the store must
verify that required fields actually exist in the current snapshot.

- **RDFS and OWL reasoning** answers "what else follows logically from these facts and
  axioms?" Missing values are treated as unknown, and the output is new derived triples or a
  logical contradiction.
- **SHACL and ShEx validation** answers "does the data at hand satisfy our structural
  contract?" Missing required values are violations, and the output is a structured report
  naming each failing focus node and, when a constraint specifies one, the failing path.

### Validating completeness with SHACL

**SHACL** (Shapes Constraint Language) defines closed-world constraints as RDF shapes. Each
`sh:NodeShape` targets a set of nodes (`sh:targetClass ops:Service`) and declares property
constraints (`sh:path`, `sh:minCount`, `sh:maxCount`, `sh:nodeKind`, `sh:uniqueLang`):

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

Sparkles exits with status `1` and pinpoints the exact defect:

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent focus=<https://ops.example/refund-worker> path=<https://ops.example/runbook> shape=_:... : Every service needs exactly one runbook IRI.
```

Running reasoning before validation is a productive pattern because SHACL shapes can
validate inferred class memberships alongside asserted triples.

**ShEx** (Shape Expressions, a W3C Community Group specification) solves the same
closed-world problem with a compact grammar-like syntax suited to data-exchange schemas,
whereas SHACL (a W3C Recommendation) lives natively as RDF triples alongside the graph.
Sparkles can enforce either language as a
[write-time validation guard](../reasoning/validation.md#write-time-validation) that rejects
non-conforming commits before they land.

## Choosing a reasoning language

More expressive logic costs more time and memory to decide. Rather than forcing every
application into worst-case exponential reasoning, W3C standardized RDFS, three **OWL 2
profiles** (RL, EL, and QL), and full **OWL 2 DL**, alongside rule extensions such as the
**SWRL** W3C Member Submission. Each OWL 2 profile achieves polynomial-time complexity for
its targeted reasoning tasks (though conjunctive query answering remains NP-complete in
query complexity across all three profiles). Picking a tier depends on where the size and
logical complexity sit.

### RDFS

RDFS covers class and property hierarchies (`rdfs:subClassOf`, `rdfs:subPropertyOf`),
`rdfs:domain`, and `rdfs:range`. Choose RDFS when taxonomy inheritance is enough and rules
do not require transitivity, `owl:sameAs`, existential restrictions, or disjointness.

### OWL 2 RL (Rule Language)

OWL 2 RL targets large instance graphs where applications want derived facts materialized
for fast SPARQL queries. It handles transitivity, `owl:sameAs`, inverse properties,
disjointness checks, and existential restrictions on the left-hand side of `rdfs:subClassOf`
— everything used in `ops-policy.ttl`. Its rule-based entailment runs in polynomial time
with respect to ontology and data size and is complete for its targeted ground-fact tasks
under the OWL 2 RL/RDF syntactic conditions. To stay rule-based, it omits existential
conclusions that invent unnamed individuals ("every service must have some unrecorded
owner"). For most application and agent-memory graphs, RDFS or OWL 2 RL is the right
starting point.

### OWL 2 EL (Existential Language)

OWL 2 EL targets ontologies with very large class hierarchies — tens or hundreds of
thousands of classes, common in medicine and engineering taxonomies. It guarantees
polynomial-time classification and consistency checking even when existential restrictions
appear on both sides of subclass and equivalence axioms, and it supports property chains.
It leaves out inverse properties, class unions, negation, and general cardinality counting.
When an ontology contains axioms outside the EL fragment, Sparkles's classifier reports
[partial or incomplete coverage](../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks)
rather than silently claiming completeness.

Unlike the RL example above, which reasoned about specific running services, EL reasons
about **class definitions themselves** before any instance exists:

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

The output contains `SubClassOf(ops:CheckoutService ops:RequiresHumanApproval)`, an
architectural fact that no line of `ops-classes.ttl` states explicitly. Computing the full
inferred class hierarchy from definitions alone is called **classification**.

### OWL 2 QL (Query Language)

OWL 2 QL targets read-heavy stores that want to keep instance data untouched and answer
schema-aware queries by **rewriting** each incoming SPARQL query against lightweight class
and property axioms at query time, achieving polynomial data complexity for query
answering. It handles basic existential claims on the right-hand side of subclass axioms,
while omitting transitivity, property chains, and counting.

### OWL 2 DL (Description Logic)

OWL 2 DL is the full decidable description logic underlying OWL 2. Choose OWL 2 DL when
definitions genuinely require class unions (`owl:unionOf`), complements
(`owl:complementOf`), or exact cardinality restrictions — for example, defining an audited
class using negation or exact counts. That expressiveness trades away guaranteed
polynomial-time worst-case bounds, and Sparkles's DL classifier reports completeness
alongside its inferred hierarchy.

### DL-safe SWRL (Semantic Web Rule Language)

SWRL (a W3C Member Submission) expresses if-then rules that compare numeric or literal
values on the same entity — something pure OWL class axioms cannot state. For example,
freezing deployments whenever a service's observed error rate exceeds its configured error
budget:

```text
errorRate(?s, ?r) ∧ errorBudget(?s, ?b) ∧ swrlb:greaterThan(?r, ?b) → FreezeDeploy(?s)
```

Sparkles evaluates [DL-safe SWRL rules](../reasoning/README.md#dl-safe-swrl-rules) alongside
the OWL 2 RL profile. **DL-safe** restricts *individual* variables (such as `?s`) to named
individuals in the graph (IRIs or named aliases), while *data* variables (such as `?r` and
`?b`) bind literal values, keeping rule evaluation decidable and predictable.

## Putting ontologies and guardrails to work with an agent

Formal semantics gives an autonomous agent deterministic guardrails that do not rely on a
language model remembering every rule in its prompt:

1. **Stage edits on a branch.** The agent writes proposed facts or policy changes to an
   isolated [branch](../storage/versioning.md#branches-and-merges) through the
   [MCP server](../ai/README.md#mcp-server) or CLI without affecting live readers.
2. **Enforce closed-world contracts.** A
   [SHACL or ShEx write guard](../reasoning/validation.md#choosing-a-validation-layer)
   validates required fields and returns structured violation messages the agent can repair.
3. **Inspect consequences before merging.** Run `--check`, query proofs with `--why`, or
   generate an
   [entailment diff](../reasoning/README.md#explanations-entailment-diffs-and-justifications)
   to see exactly which derived conclusions appear or disappear — or review asserted and
   inferred class trees side by side in the
   [ontology workbench](../visualization/ontology-workbench.md).
4. **Publish atomically.** Merging the branch commits data, axioms, and any shapes stored as
   ordinary RDF graph data together as one auditable revision. Branch-local validation
   settings and copied guard shapes do not merge across branches; the target branch's own
   configured guard or gate suite checks the merged state before it commits.

## Go deeper in Sparkles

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

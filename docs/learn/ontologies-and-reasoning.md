---
description: Turn domain policy into OWL axioms, derive facts with formal proofs, catch contradictory agent writes, contrast open-world reasoning with closed-world SHACL validation, and choose among RDFS, OWL 2 profiles, and SWRL.
---

# Ontologies and reasoning

The [telemetry query](sparql.md#named-graphs-and-annotations) follows dependency
chains and aliases explicitly. An ontology records those rules once so that a
reasoner can derive the same approval requirement for every caller using that policy.

The [reasoning profile](reasoning/profiles-and-complexity.md) limits the available
rules. [Classification](reasoning/tableau-and-classification.md) derives a biomedical
hierarchy from class definitions. [Proof maintenance](reasoning/proofs-and-maintenance.md)
tracks an approval after one source withdraws its claim.

## Operations policy

### Vocabulary, axiom, ontology, and reasoner

- **Vocabulary:** agreed classes and predicates such as `ops:Service` and `ops:dependsOn`.
  Public vocabularies like [SKOS](https://www.w3.org/TR/skos-reference/) and
  [PROV-O](https://www.w3.org/TR/prov-o/) standardize reuse across teams.
- **Axiom:** a formal rule across the domain, such as transitivity on `ops:dependsOn` or
  disjointness between auto-deploy and human-approval classes.
- **Ontology:** a vocabulary paired with its axioms.
- **Reasoner:** an inference engine deriving entailed facts with verifiable proof trees
  and reporting complete or partial classifier coverage.

The [biomedical preset](http://localhost:3030/ui/datasets?demo=bio-demo) supplies a
heart-disorder ontology and a class label shape for the workbench.

The operations example needs the dependency on the ledger before the migration.
Create a fresh dataset named `ops-rules` and upload the
[original catalog](rdf-graphs.md#named-graphs-and-the-operations-dataset). The
deployment rules go in the same dataset.

### Derived facts and proofs

Facts split across the default catalog and live telemetry combine under OWL 2 RL rules to
derive an approval requirement and catch a conflicting agent claim.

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
    agent["Agent write: ops:refund-worker a ops:AutoDeployEligible"] --> conflict["cax-dw disjointness conflict"]
    req --> conflict
```

Save this policy as `ops-policy.ttl` and upload it beside `ops-memory.trig` in the fresh
`ops-rules` dataset.

```turtle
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
```

Reasoning reads only the default graph unless configured, and the `owl:sameAs` link
lives in `https://ops.example/telemetry-feed`. The dataset page's reasoning panel
selects both inputs.

1. Choose **OWL 2 RL** as the profile.
2. Open **Input graphs and imports** and tick **Configure inputs for this run**.
3. Select `default` and `https://ops.example/telemetry-feed` under **Data graphs**.
4. Click **Materialize inferences**.

With **Materialized** selected in the Query page **Reasoning selector**, the compliance
query needs no property path and no alias handling.

```sparql
PREFIX ops: <https://ops.example/>
SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service
```

The four matches are `ops:billing-api`, `ops:checkout`, `ops:payments-gateway` and
`ops:refund-worker`.

The Why? action in Explore displays a derivation tree. The following rendering uses
example commit numbers and blank node labels.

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

The equality rule substitutes the telemetry alias, and transitivity then extends the
dependency to the ledger. Removing the telemetry graph breaks this proof even when the
catalog itself stays unchanged.

### Contradiction checks

Suppose an agent reads an outdated ticket and writes an eligible-to-deploy claim.

```sparql
PREFIX ops: <https://ops.example/>
INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }
```

The statement is syntactically valid RDF, so parsers accept it. Return to the dataset
page's reasoning panel and click **Re-run reasoning**, which reuses the recorded profile
and input graphs. Then click **Run checks** under **Consistency checks** with **Use
inferences** enabled (see [Reasoning and validation](../reasoning/README.md) for CLI and
HTTP routes). The check reports the disjoint-class conflict (text rendering).

```text
cax-dw         ops:refund-worker is an instance of the disjoint classes ops:AutoDeployEligible and ops:RequiresHumanApproval (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

The 19 diagnostics test specific inconsistency patterns. For broader consistency
checks, [OWL classification](../reasoning/owl-classification.md#owl-2-classification)
reports the coverage of the result.

## Open-world reasoning and closed-world validation

A missing runbook causes no OWL contradiction, yet an operator still needs a way to flag
incomplete records before deployment.

```mermaid
flowchart TD
    missing["Missing: ops:refund-worker ops:runbook"] --> owa["Open world (RDFS / OWL)"]
    missing --> cwa["Closed world (SHACL / ShEx)"]
    owa --> unknown["Unknown (no error)"]
    cwa --> violation["Contract violation (focus node + path)"]
```

Under the open-world assumption, another feed might supply the runbook. A
closed-world contract requires the field in the current snapshot. The Shapes
Constraint Language (SHACL) expresses that contract in RDF. The SHACL shapes
workbench accepts the following shape.

```turtle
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
```

Choose **All targets in the sample graph** in **SHACL shapes** (the page defaults to
**Explicit focus nodes**). Validating the dataset reports the missing field with focus
node and path (text rendering).

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent focus=<https://ops.example/refund-worker> path=<https://ops.example/runbook> shape=_:... : Every service needs exactly one runbook IRI.
```

The [validation chapter](validation/README.md) compares inferred and asserted
targets and expresses the service record in Shape Expressions (ShEx). Sparkles
supports both languages as [write guards](../reasoning/validation.md#write-time-validation).

## Reasoning in applications

### Reasoning profiles and rules

RDFS supports hierarchies, domains and ranges. OWL 2 RL adds rules over instances,
EL supports classification of existential definitions and QL supports query rewriting.
OWL 2 DL admits richer class expressions under global restrictions. The choice depends
on the [reasoning problem](reasoning/profiles-and-complexity.md).

OWL 2 EL classifies definitions before any instance exists. Upload `ops-classes.ttl` and run **Inferred →
Classify tree** in **Workbench → Ontology** (`/ui/workbench/ontology`).

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX owl:  <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

ops:dependsOn a owl:ObjectProperty , owl:TransitiveProperty .
ops:SensitiveStore a owl:Class .
ops:PiiStore a owl:Class ; rdfs:subClassOf ops:SensitiveStore .

ops:BillingService a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:PiiStore ] .

ops:CheckoutService a owl:Class ; rdfs:subClassOf
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:BillingService ] .

ops:RequiresHumanApproval a owl:Class ; owl:equivalentClass
    [ a owl:Restriction ; owl:onProperty ops:dependsOn ;
      owl:someValuesFrom ops:SensitiveStore ] .
```

Classification infers `SubClassOf(ops:CheckoutService ops:RequiresHumanApproval)` purely
from those definitions. For axioms outside the selected tier, Sparkles reports
[partial or incomplete coverage](../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks).

[DL-safe SWRL rules](../reasoning/README.md#dl-safe-swrl-rules) pair OWL 2 RL with
numeric or string comparisons on the same entity.

```text
errorRate(?s, ?r) ∧ errorBudget(?s, ?b) ∧ swrlb:greaterThan(?r, ?b) → FreezeDeploy(?s)
```

### Agent guardrails

An agent editing deployment policy through the [MCP server](../ai/README.md#mcp-server)
can stage proposed changes on a [branch](../storage/versioning.md#branches-and-merges).
A [write guard](../reasoning/validation.md#choosing-a-validation-layer) returns
structured violations for repair. An [entailment diff](../reasoning/README.md#explanations-entailment-diffs-and-justifications)
shows which other services would acquire approval requirements.

A merge can publish data, axioms and RDF shapes together. Branch-local validation
settings and copied guard shapes stay on their original branches. The target's
guard checks the merged state before commit.

## Further reading

- [Reasoning and validation](../reasoning/README.md) covers materialization, incremental
  maintenance, [choosing a reasoning mode](../reasoning/README.md#choosing-a-reasoning-mode),
  explanations, entailment diffs, and DL-safe SWRL rules.
- [OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification) details
  the EL and DL classifiers, DL queries, and completeness reporting.
- [SHACL, ShEx, and write guards](../reasoning/validation.md) covers validation reports,
  [write-time validation](../reasoning/validation.md#write-time-validation), and
  [drafting shapes](../reasoning/validation.md#schema-discovery-and-drafted-shapes).
- The [ontology workbench](../visualization/ontology-workbench.md) edits OWL classes, SKOS
  thesauri, and SHACL shapes in the browser with live classification.

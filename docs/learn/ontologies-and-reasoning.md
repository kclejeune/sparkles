---
description: Turn domain policy into OWL axioms, derive facts with formal proofs, catch contradictory agent writes, contrast open-world reasoning with closed-world SHACL validation, and choose among RDFS, OWL 2 profiles, and SWRL.
---

# Ontologies and reasoning

The cross-graph query on the [previous page](sparql.md#named-graphs-and-annotations)
hard-coded two domain rules inside one path expression: dependencies are transitive (`+`),
and `owl:sameAs` applies in both directions. Repeating those rules in every query breaks
as soon as a tool omits a branch or policy adds a new store class.

An **ontology** stores domain rules once as RDF triples beside the data. A deterministic
reasoner derives consequences uniformly for every query and flags contradictions before an
agent acts on conflicting beliefs.

## Vocabulary, axiom, ontology, and reasoner

- **Vocabulary:** agreed classes and predicates such as `ops:Service` and `ops:dependsOn`.
  Public vocabularies like [SKOS](https://www.w3.org/TR/skos-reference/) and
  [PROV-O](https://www.w3.org/TR/prov-o/) standardize reuse across teams.
- **Axiom:** a formal rule across the domain, such as transitivity on `ops:dependsOn` or
  disjointness between auto-deploy and human-approval classes.
- **Ontology:** a vocabulary paired with its axioms.
- **Reasoner:** an inference engine deriving entailed facts with verifiable proof trees
  and reporting complete or partial classifier coverage.

To inspect OWL classification and SHACL shapes interactively with zero setup, start
`sparkles serve` and open
[http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo).
It loads a heart-disorder ontology and a `NamedClassLabelShape` graph ready for
**Workbench → Ontology** and **Workbench → SHACL shapes**.

To follow the exact operations policy below, create a fresh dataset (for example
`ops-rules`) on `/ui/datasets` and upload `ops-memory.trig` from
[RDF graphs](rdf-graphs.md#named-graphs-and-the-operations-dataset) alongside the Turtle
snippets below. Using a fresh dataset keeps the SPARQL page's migration update from
changing these results.

## Derived facts and proofs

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
`ops-rules` dataset:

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
lives in `https://ops.example/telemetry-feed`. In the dataset page's reasoning panel:

1. Choose **OWL 2 RL** as the profile.
2. Open **Input graphs and imports** and tick **Configure inputs for this run**.
3. Select `default` and `https://ops.example/telemetry-feed` under **Data graphs**.
4. Click **Materialize inferences**.

With **Materialized** selected in the Query page **Reasoning selector**, the compliance
query needs no property path and no alias handling:

```sparql
SELECT ?service WHERE { ?service a ops:RequiresHumanApproval } ORDER BY ?service
```

Four resources match even though no source tagged them directly: `ops:billing-api`,
`ops:checkout`, `ops:payments-gateway`, and `ops:refund-worker`. Selecting a derived edge
or clicking **Why?** in Explore displays the derivation tree (shown here in text
rendering):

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

- **`eq-rep-o`:** resolves the alias in `ops:telemetry-feed`.
- **`prp-trp`:** chains transitivity to `ops:ledger-db`.
- **`cax-sco` and `cls-svf1`:** apply the policy restriction.

When a conclusion is disputed, the proof names the exact asserted triple or axiom to
inspect.

## Contradiction checks

Suppose an agent reads an outdated ticket and writes an eligible-to-deploy claim:

```sparql
INSERT DATA { ops:refund-worker a ops:AutoDeployEligible }
```

The statement is syntactically valid RDF, so parsers accept it. Return to the dataset
page's reasoning panel and click **Re-run reasoning**, which reuses the recorded profile
and input graphs. Then click **Run checks** under **Consistency checks** with **Use
inferences** enabled (see [Reasoning and validation](../reasoning/README.md) for CLI and
HTTP routes). The check reports the disjoint-class conflict (text rendering):

```text
cax-dw         ops:refund-worker is an instance of the disjoint classes ops:AutoDeployEligible and ops:RequiresHumanApproval (uses inferences)
violations-found: 1 finding (19 checks; this is not a full OWL consistency check)
```

Those 19 checks catch common OWL 2 RL inconsistencies over derived facts; full consistency
checking over richer axioms lives in
[OWL 2 classification](../reasoning/owl-classification.md#owl-2-classification).

## Open-world reasoning and closed-world validation

The reasoner raised no warning that `ops:refund-worker` has no `ops:runbook`, because
reasoning and validation make opposite assumptions about missing data:

```mermaid
flowchart TD
    missing["Missing: ops:refund-worker ops:runbook"] --> owa["Open world (RDFS / OWL)"]
    missing --> cwa["Closed world (SHACL / ShEx)"]
    owa --> unknown["Unknown, not false (no error)"]
    cwa --> violation["Contract violation (focus node + path)"]
```

Under the **open-world assumption (OWA)**, an absent triple means *unknown*; another feed
might supply a runbook later. Under the **closed-world assumption (CWA)**, operational
checks confirm that required fields exist in the current snapshot.

**SHACL** (Shapes Constraint Language) stores closed-world contracts as RDF shapes so they
version beside the data. Upload this shape or inspect it in
**Workbench → SHACL shapes** (`/ui/workbench/shapes`):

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
node and path (text rendering):

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent focus=<https://ops.example/refund-worker> path=<https://ops.example/runbook> shape=_:... : Every service needs exactly one runbook IRI.
```

Running reasoning before validation lets SHACL check inferred class memberships beside
asserted triples. **ShEx** (Shape Expressions, a W3C Community Group specification) offers
a compact grammar for similar contracts, and Sparkles enforces either language as a
[write-time validation guard](../reasoning/validation.md#write-time-validation) before
commits land.

## Reasoning profiles and rules

Richer logic costs more time and memory. W3C standardized RDFS, three polynomial-time
**OWL 2 profiles** (RL, EL, QL), and full **OWL 2 DL**, alongside the **SWRL** W3C Member
Submission (conjunctive query answering stays NP-complete in query complexity across all
three profiles).

| Profile | Primary focus | Key tradeoff |
|---|---|---|
| **RDFS** | Class/property hierarchies, domains, ranges. | No transitivity, `owl:sameAs`, restrictions, or disjointness. |
| **OWL 2 RL** | Instance graphs with materialized rules. | No invented unnamed individuals; strong default for apps and agents. |
| **OWL 2 EL** | Large class taxonomies and definitions. | No inverse properties, unions, negation, or general cardinality. |
| **OWL 2 QL** | Query-time rewriting on read-heavy stores. | No transitivity, property chains, or counting. |
| **OWL 2 DL** | Full decidable logic (unions, complements, cardinality). | Trades away polynomial worst-case bounds. |
| **DL-safe SWRL** | Literal comparisons (`swrlb:`) inside OWL 2 RL rules. | Individual variables stay bound to named individuals in the graph. |

Where OWL 2 RL reasoned over running instances above, OWL 2 EL classifies **class
definitions** before any instance exists. Upload `ops-classes.ttl` and run **Inferred →
Classify tree** in **Workbench → Ontology** (`/ui/workbench/ontology`):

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
from those definitions. For axioms outside EL, Sparkles reports
[partial or incomplete coverage](../reasoning/owl-classification.md#completeness-partial-results-and-benchmarks).

[DL-safe SWRL rules](../reasoning/README.md#dl-safe-swrl-rules) pair OWL 2 RL with
numeric or string comparisons on the same entity:

```text
errorRate(?s, ?r) ∧ errorBudget(?s, ?b) ∧ swrlb:greaterThan(?r, ?b) → FreezeDeploy(?s)
```

## Agent guardrails

Formal semantics gives autonomous agents deterministic checks independent of prompt
instructions:

1. **Stage edits on a branch:** isolate proposed facts or policy edits on a
   [branch](../storage/versioning.md#branches-and-merges) through the
   [MCP server](../ai/README.md#mcp-server) or API without exposing drafts to live readers.
2. **Enforce closed-world contracts:** run a
   [SHACL or ShEx write guard](../reasoning/validation.md#choosing-a-validation-layer) that
   returns structured violations an agent can repair.
3. **Inspect consequences before merging:** check inconsistency diagnostics, trace proofs
   in **Why?**, generate an
   [entailment diff](../reasoning/README.md#explanations-entailment-diffs-and-justifications),
   or compare asserted and inferred trees in the
   [ontology workbench](../visualization/ontology-workbench.md).
4. **Publish atomically:** merge data, axioms, and RDF-stored shapes in one auditable
   commit. Branch-local validation settings and copied guard shapes do not merge across
   branches; the target branch's guard checks the merged state before commit.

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

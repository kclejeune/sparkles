---
description: Learn how to enforce required fields, datatypes, and cardinality contracts on RDF graphs using SHACL and ShEx shapes, combining open-world inference with closed-world write guards.
---

# Validation with SHACL and ShEx

Knowledge graphs built from external imports, curated ontologies, and automated pipelines must verify that incoming RDF graphs satisfy structural contracts: required properties must be present, literals must carry expected datatypes and ranges, and cardinalities must stay within bounds. RDFS and OWL 2 cannot enforce those checks because they operate under the **Open-World Assumption (OWA)**, where a missing triple is unknown, and **No Unique-Name Assumption (No-UNA)**, where two distinct IRIs may denote the same entity.

Checking required fields, datatypes, and counts (analogous to SQL `NOT NULL` or [JSON Schema](https://json-schema.org/)) requires a dedicated **closed-world validation** layer. In [Inference, profiles, and proofs](reasoning-and-proofs.md), OWL 2 RL inferred that `ops:refund-worker` requires human approval while leaving its missing `ops:runbook` triple unreported. Two RDF shape languages, **[SHACL](https://www.w3.org/TR/shacl/)** (Shapes Constraint Language) and **[ShEx](https://shex.io/shex-semantics/)** (Shape Expressions), check both asserted and inferred triples against explicit structural shapes before commit.

## Inference vs. validation

Ontologies and shape languages answer opposite questions about the same RDF dataset:

- **Open-world reasoning (RDFS / OWL 2):** treats the graph as an incomplete description of the world. A missing `ops:runbook` triple is unknown, and two distinct owner IRIs might refer to the same team via `owl:sameAs`.
- **Closed-world validation (SHACL / ShEx):** treats a concrete graph snapshot as complete for the contract being checked, and treats distinct RDF terms as distinct values (Closed-World Assumption plus Unique-Name Assumption). A missing `ops:runbook` fails immediately with a structured violation naming the offending focus node (the graph node being validated) and property path.

| Task | Engine | Missing `ops:runbook` |
|---|---|---|
| Derive implicit facts from the graph | RDFS / OWL reasoner | Treated as unknown; no error. |
| Check required fields, types, and counts | SHACL / ShEx validator | Violation naming focus node and path. |

## Inference and validation order

Pipelines place validation either before or after reasoning depending on what they enforce:

- **Validating raw asserted data (ingest boundary):** checks incoming payloads before reasoning runs. This gate catches malformed literals, wrong node kinds, missing identifiers, or unpermitted predicates immediately on write.
- **Validating the entailed graph (policy boundary):** runs the open-world reasoner *first*, then evaluates closed-world shapes against the union of asserted and inferred triples.

```mermaid
flowchart TD
    data["Asserted graph<br/>(ops-catalog.trig)"] --> owl["1. Open-world reasoner<br/>(OWL)"]
    owl --> derived["Entailed types<br/>(refund-worker a<br/>RequiresHumanApproval)"]
    data --> val["2. Closed-world validator<br/>(SHACL / ShEx)"]
    derived --> val
    val -->|"conforms"| ok["Snapshot accepted"]
    val -->|"violation"| err["Validation report<br/>(focus node + path)"]
```

Validating the entailed graph turns indirect logical facts into enforceable contracts. A shape targeting `ops:RequiresHumanApproval` checks `ops:refund-worker` for a runbook and approval group even though no asserted triple ever tagged `ops:refund-worker` with that class directly; OWL inferred the class across the telemetry alias and dependency chain, and SHACL enforced the closed-world rule on the inferred result.

## SHACL

**[SHACL](https://www.w3.org/TR/shacl/)** (Shapes Constraint Language) is the W3C Recommendation for validating RDF graphs.

A SHACL **shapes graph** is itself encoded in RDF triples and evaluated against a **data graph** to produce a structured **validation report** containing a boolean conformance flag and one result entry per violation (identifying the focus node, property path, failing constraint component, and severity).

### Node and property shapes

SHACL defines node shapes and property shapes:

- **Node shapes (`sh:NodeShape`):** select **focus nodes** in the data graph using target declarations (such as `sh:targetClass` for class members, `sh:targetNode` for explicit IRIs, or subject/object targets of a predicate) and attach constraints to them.
- **Property shapes (`sh:PropertyShape`):** follow a predicate or SPARQL-style property path (`sh:path`) from each focus node and constrain the reachable values by cardinality (`sh:minCount`, `sh:maxCount`), node kind, datatype, language uniqueness, numeric bounds, or regular expressions.

By default, SHACL shapes are **open** with respect to unlisted predicates (a resource may carry extra properties not mentioned in the shape). Setting `sh:closed true` closes a shape so any unexpected predicate produces a violation.

Save the following shapes graph as `ops-shapes.ttl` to enforce labels, ownership, and a mandatory runbook on every service (`ops:ServiceShape`), plus at least one approver group (`ops:approverGroup`) on every approval-gated service (`ops:ApprovalGatedShape`):

```turtle
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh:   <http://www.w3.org/ns/shacl#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:ServiceShape a sh:NodeShape ;
    sh:targetClass ops:Service ;
    sh:property [
        sh:path rdfs:label ;
        sh:minCount 1 ;
        sh:uniqueLang true
    ] ;
    sh:property [
        sh:path ops:owner ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:nodeKind sh:IRI
    ] ;
    sh:property [
        sh:path ops:runbook ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:nodeKind sh:IRI ;
        sh:message "Every service needs exactly one runbook IRI."
    ] .

ops:ApprovalGatedShape a sh:NodeShape ;
    sh:targetClass ops:RequiresHumanApproval ;
    sh:property [
        sh:path ops:approverGroup ;
        sh:minCount 1 ;
        sh:nodeKind sh:IRI ;
        sh:message "Approval-gated services need at least one approver group."
    ] .
```

When evaluated against `ops-catalog.trig`, `ops:ServiceShape` fails with one `MinCountConstraintComponent` violation on `ops:refund-worker` for the missing runbook path.

When evaluated against the entailed graph from [Inference, profiles, and proofs](reasoning-and-proofs.md), `ops:ApprovalGatedShape` also catches all four inferred approval-gated service IRIs (three equivalence classes under the known `owl:sameAs` relationships) until each records an `ops:approverGroup`.

> **Check your intuition:** `ops:ApprovalGatedShape` targets `ops:RequiresHumanApproval` and requires an `ops:approverGroup`. If that shape runs strictly against raw `ops-catalog.trig` without reasoning, does it flag `ops:refund-worker`?

<details>
<summary>Reveal answer</summary>

No. No asserted triple in `ops-catalog.trig` tags `ops:refund-worker` as `ops:RequiresHumanApproval`. That membership appears only after OWL reasoning closes the telemetry alias and transitive dependency chain, so policy shapes targeting inferred classes must validate the entailed graph.

</details>

### SHACL Compact Syntax

Authoring nested blank nodes in Turtle becomes verbose on large schemas. **[SHACL Compact Syntax (SHACLC)](https://w3c.github.io/shacl/shacl-compact-syntax/)** expresses the same SHACL core constraints in a concise grammar without manual blank nodes:

```text
PREFIX ops:  <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

shape ops:ServiceShape -> ops:Service {
  rdfs:label uniqueLang=true [1..*] .
  ops:owner IRI [1..1] .
  ops:runbook IRI [1..1] .
}
```

**SHACL Core** (the built-in declarative vocabulary of constraint components in W3C SHACL) handles direct property-pair comparisons on the same node (such as `sh:lessThanOrEquals` between a creation date and a review date).

For multi-hop or arithmetic business rules that core constraint components cannot express (such as verifying that a service's `ops:sloTarget` does not exceed the `ops:sloTarget` of its dependencies), **[SHACL-SPARQL](https://www.w3.org/TR/shacl/#sparql-constraints)** embeds a SPARQL `SELECT` query directly inside a shape to flag matching violations.

## ShEx

**[ShEx](https://shex.io/shex-semantics/)** (Shape Expressions, developed by the W3C ShEx Community Group) approaches RDF validation as a **graph grammar**, analogous to RelaxNG (an XML schema grammar) or TypeScript structural interfaces for graph neighborhoods.

### Schemas and shape maps

SHACL embeds target selection inside the shapes graph (`sh:targetClass`), binding validation to global classes. ShEx separates shape structure from node selection:

- **ShEx schema:** defines reusable structural blueprints describing the allowed outgoing (and inverse incoming) edges, value types, and cardinalities of a node, without hard-coding which graph nodes must match each shape.
- **Shape map:** pairs concrete graph nodes (or query patterns such as `{FOCUS a ops:Service}`) with shape names at validation time, following the [ShapeMap](https://shexspec.github.io/shape-map/) specification.

This separation fits data-exchange boundaries where one RDF graph serves multiple consumers with different structural expectations: an ingestion pipeline validates strict completeness against one shape map, while a lightweight export validates a minimal subset against another.

```mermaid
flowchart TD
    subgraph shaclTrack["SHACL (targets inside shapes)"]
        direction TB
        sd["Data graph"] --> sv["SHACL validator"]
        sg["Shapes graph<br/>(sh:targetClass)"] --> sv
        sv --> sr["Validation report"]
    end
    subgraph shexTrack["ShEx (decoupled shape maps)"]
        direction TB
        xd["Data graph"] --> xv1["ShEx run 1"]
        xs["Reusable ShEx<br/>schema"] --> xv1
        xm1["Ingest shape map"] --> xv1
        xv1 --> xr1["Strict report"]
        xd --> xv2["ShEx run 2"]
        xs --> xv2
        xm2["Export shape map"] --> xv2
        xv2 --> xr2["Subset report"]
    end
    shaclTrack ~~~ shexTrack
```

> **Check your intuition:** Suppose one RDF dataset must satisfy a strict completeness schema on internal ingest and a narrower subset schema when exported to an external partner. Which validation mechanism keeps node targeting separate from shape structure?

<details>
<summary>Reveal answer</summary>

ShEx with external shape maps. Because a ShEx schema defines structural blueprints without hard-coding global `sh:targetClass` bindings, each pipeline supplies its own shape map over the same dataset.

</details>

### ShEx Compact Syntax

Here is the operations service, dependency component, and approval contract (`ops:ServiceShape`, `ops:ComponentShape`, and `ops:ApprovalGatedShape`) written in **[ShEx Compact Syntax](https://shex.io/shex-semantics/#shexc)** (`ops-schema.shex`):

```text
PREFIX ops:  <https://ops.example/>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

ops:ServiceShape EXTRA a {
  a [ops:Service] ;
  rdfs:label rdf:langString + ;
  ops:owner IRI ;
  ops:runbook IRI ;
  ops:sloTarget xsd:decimal ? ;
  ops:dependsOn @ops:ComponentShape *
}

ops:ComponentShape {
  rdfs:label rdf:langString *
}

ops:ApprovalGatedShape {
  ops:approverGroup IRI +
}
```

Each triple constraint uses regular-expression cardinality markers: omitted means exactly one, `?` means zero or one, `+` means one or more, and `*` means zero or more.

The modifier `EXTRA a` lets a service hold additional `rdf:type` values (such as inferred `ops:RequiresHumanApproval`) while still matching the shape.

The nested `@ops:ComponentShape` reference is **acyclic** (pointing from services to components, not back) and checks dependency labels as language-tagged strings. Zero-or-more cardinality allows unlabelled aliases such as `ops:payments-gateway` before alias reasoning merges them.

Like `ops-shapes.ttl`, this schema rejects `ops:refund-worker` on raw `ops-catalog.trig` for its missing `ops:runbook` and rejects inferred `ops:RequiresHumanApproval` services lacking `ops:approverGroup`.

It also checks `rdf:langString` datatypes, optional `xsd:decimal` SLO targets, and nested dependency labels, while omitting SHACL's `sh:uniqueLang true` (which core ShEx does not express natively).

## SHACL vs. ShEx

### Feature comparison

| Aspect | SHACL | ShEx |
|---|---|---|
| Specification status | W3C Recommendation. | W3C Community Group specification. |
| Representation | Native RDF shapes graph (plus SHACLC). | Compact grammar syntax (plus JSON/RDF forms). |
| Target binding | Declared inside shapes (`sh:targetClass`). | External shape map supplied per validation run. |
| Custom rules | Embedded SHACL-SPARQL queries. | Semantic actions and grammar composition. |

Choose **SHACL** when validation contracts live inside the RDF dataset beside the ontology, bind naturally to classes (including inferred OWL classes), or rely on embedded SPARQL rules. Choose **ShEx** when describing recursive graph grammars, validating distinct views of one graph with external shape maps, or exchanging concise structural interfaces between pipelines.

### Recursive shape complexity

Validation cost depends on whether shapes reference each other cyclically and whether triple expressions require non-deterministic choice.

- **Non-recursive SHACL Core shapes:** checking local property constraints and acyclic nested shapes runs in polynomial time ($\text{PTIME}$ data complexity, scaling polynomially in graph size), inspecting each focus node's reachable neighborhood deterministically.
- **Recursive shapes and cyclic negation:** suppose `ops:SafeServiceShape` requires every dependency target to satisfy that same shape, or combines cyclic references with negation (`sh:not` in SHACL or `NOT` in ShEx).

  Under proposed recursive extensions to SHACL, such as assignment-based semantics ([Corman, Reutter, and Savković, 2018](https://doi.org/10.1007/978-3-030-00671-6_19)) and stable-model semantics ([Andreşel et al., 2020, *Stable Model Semantics for Recursive SHACL*](https://bia.unibz.it/esploro/outputs/conferenceProceeding/Stable-Model-Semantics-for-Recursive-SHACL/991006938875501241)), validating recursive shapes is **$\text{NP}$-complete** in data complexity (with no known polynomial worst-case algorithm), and unstratified cyclic negation (cycles that pass through negation) can yield zero consistent assignments or multiple conflicting ones.

W3C SHACL 1.0 Core leaves recursive shape semantics undefined. ShEx supports recursive validation only for **stratified** schemas, where shapes can be ordered into layers so no dependency cycle crosses a negation ([Boneva, Labra Gayo, and Prud'hommeaux, 2017](https://doi.org/10.1007/978-3-319-68288-4_7)), and prohibits dependency cycles that contain a negated reference.

Stratification alone does not guarantee polynomial time for general ShEx schemas, because non-deterministic regular bag expressions (patterns over unordered multisets of edges) and disjunctions stay $\text{NP}$-complete unless restricted to deterministic fragments.

## Write-time guards and release gates

Batch SHACL or ShEx audits catch broken triples only after dashboards and agents have already read them. Running validation on the write path stops invalid triples before they land:

- **Write-time guards:** check shapes incrementally on the affected neighborhood of each update before commit, rejecting invalid writes immediately while optionally grandfathering existing violations during migrations.
- **Protected branch gates:** combine SHACL or ShEx suites, OWL consistency and unsatisfiability checks, and regression SPARQL queries on staging branches so ontology edits, shapes, and data merge together only when all checks pass.

Across the full operations pipeline, RDF 1.2 stores the service catalog, telemetry feed, and provenance reviews; SPARQL queries and updates them atomically; OWL 2 RL derives `ops:RequiresHumanApproval` with inspectable proofs; and SHACL or ShEx write guards block missing runbooks and approver groups on asserted and inferred classes.

## In Sparkles

Sparkles validates local stores and live HTTP datasets against SHACL Turtle, SHACL Compact Syntax (`.shaclc`), and ShEx schemas with shape maps. Validate the local `./ops-book` store created in [Graphs, IRIs, and triples](rdf-graphs.md):

```sh
sparkles graph validate shacl --store ./ops-book --shapes ops-shapes.ttl --format text
```

```text
conforms: false (1 result)
  [Violation] MinCountConstraintComponent
    focus: <https://ops.example/refund-worker>
    path:  <https://ops.example/runbook>
    shape: _:b2
    msg:   Every service needs exactly one runbook IRI.
```

Run the corresponding ShEx check over `ops:Service` instances with an inline shape map (pair `{FOCUS a ops:RequiresHumanApproval}@ops:ApprovalGatedShape` on an entailed graph to check approval groups):

```sh
sparkles graph validate shex --store ./ops-book \
  --schema ops-schema.shex \
  --shape-map '{FOCUS a ops:Service}@ops:ServiceShape'
```

Sparkles also enforces SHACL and ShEx schemas as incremental write-time guards (returning [HTTP 422 Unprocessable Content](https://www.rfc-editor.org/rfc/rfc9110.html#status.422) on violation), compiles OWL-derived constraints into closed-world guards, and ships a multi-shape demo in `docs/demo/network.shex` and `docs/demo/network.smap`. See [SHACL, ShEx, and write guards](../features/validation-and-guards.md).

In the browser UI, the Dataset **Validate** panel runs SHACL and ShEx schemas alongside OWL 2 RL consistency checks:

![Dataset Validate panel with SHACL and ShEx tabs showing nonconformant shape-map validation results beside OWL 2 RL consistency checks](../images/validate.png)

The Explore validation overlay highlights SHACL violations directly on graph nodes with guard-checked fix previews:

![Explore graph validation overlay showing SHACL violation badges, severity legend, and a guard-checked fix preview](../images/validation-overlay.png)

Continue to [Ontology alignment](ontology-alignment.md) to connect independently authored vocabularies with upper ontologies, mapping standards, locality modules, and governed release workflows, or jump ahead to [Applied use cases](use-cases/README.md).

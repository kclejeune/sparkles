---
description: Learn how to enforce required fields, datatypes, and cardinality contracts on RDF graphs using SHACL and ShEx shapes, combining open-world inference with closed-world write guards.
---

# Validation with SHACL and ShEx

Knowledge graphs built from external imports, curated ontologies, and automated pipelines must verify that incoming RDF graphs satisfy structural contracts: required properties must be present, literals must carry expected datatypes and ranges, and cardinalities must stay within bounds. RDFS and OWL 2 cannot enforce those checks because they operate under the **Open-World Assumption (OWA)**, where a missing triple is unknown, and **No Unique-Name Assumption (No-UNA)**, where two distinct IRIs may denote the same entity.

Checking required fields, datatypes, and counts (analogous to SQL `NOT NULL` or [JSON Schema](https://json-schema.org/)) requires a dedicated **closed-world validation** layer.

In the shared Software Bill of Materials (SBOM) dataset (`sbom-kb.trig` from [Graphs, IRIs, and triples](rdf-graphs.md)), three shipped services (Gateway API, Billing Worker, and Auth Proxy) depend on shared libraries, and release gates require every affected service to carry a security review ticket (`sbom:reviewTicket`). Gateway API and Billing Worker carry tickets, while Auth Proxy depends on a legacy alias equated with vulnerable library ASN.1 Parser by the external advisory feed and omits a ticket. Paired with the ontology from [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md), OWL 2 RL ([Inference, profiles, and proofs](reasoning-and-proofs.md)) infers that `sbom:auth-proxy` belongs to `sbom:AffectedArtifact` while leaving its missing ticket unreported. Two RDF shape languages, **[SHACL](https://www.w3.org/TR/shacl/)** (Shapes Constraint Language) and **[ShEx](https://shex.io/shex-semantics/)** (Shape Expressions), check both asserted and inferred triples against explicit structural shapes before commit.

## Inference vs. validation

Ontologies and shape languages answer opposite questions about the same RDF dataset:

- **Open-world reasoning (RDFS / OWL 2):** treats the graph as an incomplete description of the world. A missing `sbom:reviewTicket` triple is unknown, and two distinct package IRIs might refer to the same library via `owl:sameAs`.
- **Closed-world validation (SHACL / ShEx):** treats a concrete graph snapshot as complete for the contract being checked, and treats distinct RDF terms as distinct values (Closed-World Assumption plus Unique-Name Assumption). A missing `sbom:reviewTicket` fails immediately with a structured violation naming the offending focus node (the graph node being validated) and property path.

| Task | Engine | Missing `sbom:reviewTicket` |
|---|---|---|
| Derive implicit facts from the graph | RDFS / OWL reasoner | Treated as unknown; no error. |
| Check required fields, types, and counts | SHACL / ShEx validator | Violation naming focus node and path. |

## Inference and validation order

Pipelines place validation either before or after reasoning depending on what they enforce:

- **Validating raw asserted data (ingest boundary):** checks incoming payloads before reasoning runs. This gate catches malformed literals, wrong node kinds, missing identifiers, or unpermitted predicates immediately on write.
- **Validating the entailed graph (policy boundary):** runs the open-world reasoner *first*, then evaluates closed-world shapes against the union of asserted and inferred triples.

```mermaid
flowchart TD
    data["Asserted graph<br/>(sbom-kb.trig)"] --> owl["1. Open-world reasoner<br/>(OWL)"]
    owl --> derived["Entailed types<br/>(auth-proxy a<br/>AffectedArtifact)"]
    data --> val["2. Closed-world validator<br/>(SHACL / ShEx)"]
    derived --> val
    val -->|"conforms"| ok["Snapshot accepted"]
    val -->|"violation"| err["Validation report<br/>(focus node + path)"]
```

Validating the entailed graph turns indirect logical facts into enforceable contracts. A shape targeting `sbom:AffectedArtifact` checks `sbom:auth-proxy` for a security review ticket even though no asserted triple ever tagged `sbom:auth-proxy` with that class directly; OWL inferred the class across the advisory-feed alias and dependency-advisory chain, and SHACL enforced the closed-world rule on the inferred result.

## SHACL

**[SHACL](https://www.w3.org/TR/shacl/)** (Shapes Constraint Language) is the W3C Recommendation for validating RDF graphs.

A SHACL **shapes graph** is itself encoded in RDF triples and evaluated against a **data graph** to produce a structured **validation report** containing a boolean conformance flag and one result entry per violation (identifying the focus node, property path, failing constraint component, and severity).

### Node and property shapes

SHACL defines node shapes and property shapes:

- **Node shapes (`sh:NodeShape`):** select **focus nodes** in the data graph using target declarations (such as `sh:targetClass` for class members, `sh:targetNode` for explicit IRIs, or subject/object targets of a predicate) and attach constraints to them.
- **Property shapes (`sh:PropertyShape`):** follow a predicate or SPARQL-style property path (`sh:path`) from each focus node and constrain the reachable values by cardinality (`sh:minCount`, `sh:maxCount`), node kind, datatype, language uniqueness, numeric bounds, or regular expressions.

By default, SHACL shapes are **open** with respect to unlisted predicates (a resource may carry extra properties not mentioned in the shape). Setting `sh:closed true` closes a shape so any unexpected predicate produces a violation.

Save the following shapes graph as `sbom-shapes.ttl` to enforce unique language labels and a mandatory license string on every release artifact (`sbom:ReleaseArtifactShape`), plus a mandatory security review ticket (`sbom:reviewTicket`) on every inferred affected artifact (`sbom:AffectedArtifactShape`):

```turtle
PREFIX sbom: <https://example.org/sbom#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh:   <http://www.w3.org/ns/shacl#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:ReleaseArtifactShape a sh:NodeShape ;
    sh:targetClass sbom:ReleaseArtifact ;
    sh:property [
        sh:path rdfs:label ;
        sh:uniqueLang true
    ] ;
    sh:property [
        sh:path sbom:license ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:datatype xsd:string ;
        sh:message "Every release artifact needs exactly one SPDX license string."
    ] .

sbom:AffectedArtifactShape a sh:NodeShape ;
    sh:targetClass sbom:AffectedArtifact ;
    sh:property [
        sh:path sbom:reviewTicket ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:datatype xsd:string ;
        sh:message "Every affected release artifact needs a security review ticket."
    ] .
```

When evaluated against raw `sbom-kb.trig`, `sbom:ReleaseArtifactShape` passes on all three release artifacts because each declares `sbom:license "Apache-2.0"`, and `sbom:AffectedArtifactShape` sees zero focus nodes.

When evaluated against the entailed graph produced by OWL 2 RL over `sbom-kb.trig`, `sbom:advisory-feed`, and the supply-chain ontology, gateway-api (SEC-1042) and billing-worker (SEC-1043) pass, while `sbom:AffectedArtifactShape` fails with one `MinCountConstraintComponent` violation on `sbom:auth-proxy` for its missing review ticket.

> **Check your intuition:** `sbom:AffectedArtifactShape` targets `sbom:AffectedArtifact` and requires an `sbom:reviewTicket`. If that shape runs strictly against raw `sbom-kb.trig` without reasoning, does it flag `sbom:auth-proxy`?

<details>
<summary>Reveal answer</summary>

No. No asserted triple in `sbom-kb.trig` tags `sbom:auth-proxy` as `sbom:AffectedArtifact`. That membership appears only after OWL reasoning closes the advisory-feed alias and dependency-advisory chain, so policy shapes targeting inferred classes must validate the entailed graph.

</details>

### SHACL Compact Syntax

Authoring nested blank nodes in Turtle becomes verbose on large schemas. **[SHACL Compact Syntax (SHACLC)](https://w3c.github.io/shacl/shacl-compact-syntax/)** expresses the same SHACL core constraints in a concise grammar without manual blank nodes:

```text
PREFIX sbom: <https://example.org/sbom#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

shape sbom:ReleaseArtifactShape -> sbom:ReleaseArtifact {
  rdfs:label uniqueLang=true [0..*] .
  sbom:license xsd:string [1..1] .
}

shape sbom:AffectedArtifactShape -> sbom:AffectedArtifact {
  sbom:reviewTicket xsd:string [1..1] .
}
```

**SHACL Core** (the built-in declarative vocabulary of constraint components in W3C SHACL) handles direct property-pair comparisons on the same node (such as `sh:lessThanOrEquals` between an advisory's disclosure date and its remediation deadline).

**[SHACL-SPARQL](https://www.w3.org/TR/shacl/#sparql-constraints)** embeds a SPARQL `SELECT` query inside a shape to check constraints beyond SHACL Core. For example, a query can sum the binary sizes of a release artifact's transitive dependencies and flag releases that exceed a deployment budget.

## ShEx

**[ShEx](https://shex.io/shex-semantics/)** (Shape Expressions, developed by the W3C ShEx Community Group) approaches RDF validation as a **graph grammar**, analogous to RelaxNG (an XML schema grammar) or TypeScript structural interfaces for graph neighborhoods.

### Schemas and shape maps

SHACL embeds target selection inside the shapes graph (`sh:targetClass`), binding validation to global classes. ShEx separates shape structure from node selection:

- **ShEx schema:** defines reusable structural blueprints describing the allowed outgoing (and inverse incoming) edges, value types, and cardinalities of a node, without hard-coding which graph nodes must match each shape.
- **Shape map:** pairs concrete graph nodes (or query patterns such as `{FOCUS a sbom:ReleaseArtifact}`) with shape names at validation time, following the [ShapeMap](https://shexspec.github.io/shape-map/) specification.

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

> **Check your intuition:** Suppose one RDF dataset must satisfy a strict completeness schema on internal release gates and a narrower subset schema when exported to an external partner. Which validation mechanism keeps node targeting separate from shape structure?

<details>
<summary>Reveal answer</summary>

ShEx with external shape maps. Because a ShEx schema defines structural blueprints without hard-coding global `sh:targetClass` bindings, each pipeline supplies its own shape map over the same dataset.

</details>

### ShEx Compact Syntax

Here is the release artifact, dependency component, security advisory, and affected artifact contract written in **[ShEx Compact Syntax](https://shex.io/shex-semantics/#shexc)** (`sbom-schema.shex`):

```text
PREFIX sbom: <https://example.org/sbom#>
PREFIX rdf:  <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>

sbom:ReleaseArtifactShape EXTRA a {
  a [sbom:ReleaseArtifact] ;
  rdfs:label rdf:langString * ;
  sbom:license xsd:string ;
  sbom:reviewTicket xsd:string ? ;
  sbom:dependsOn @sbom:ComponentShape *
}

sbom:ComponentShape {
  rdfs:label rdf:langString * ;
  sbom:affectedBy @sbom:SecurityAdvisoryShape *
}

sbom:SecurityAdvisoryShape {
  sbom:cvssScore xsd:decimal ?
}

sbom:AffectedArtifactShape {
  sbom:reviewTicket xsd:string
}
```

Each triple constraint uses regular-expression cardinality markers: omitted means exactly one, `?` means zero or one, `+` means one or more, and `*` means zero or more.

The modifier `EXTRA a` lets a release artifact hold additional `rdf:type` values (such as inferred `sbom:AffectedArtifact`) while still matching the shape.

The nested `@sbom:ComponentShape` and `@sbom:SecurityAdvisoryShape` references are **acyclic**, traversing from release artifacts to direct dependencies and from components along `sbom:affectedBy` to linked security advisories.

Zero-or-more label cardinality allows unlabelled aliases such as `sbom:libasn1-legacy` before alias reasoning merges them, while the advisory shape checks optional `sbom:cvssScore` values as `xsd:decimal`.

Like `sbom-shapes.ttl`, this schema accepts all three release artifacts under `sbom:ReleaseArtifactShape` and rejects `sbom:auth-proxy` under `sbom:AffectedArtifactShape` on the entailed graph for its missing `sbom:reviewTicket`.

It also checks `rdf:langString` datatypes, nested component and advisory shapes, and optional `xsd:decimal` CVSS scores on linked advisories, while omitting SHACL's `sh:uniqueLang true` (which core ShEx does not express natively).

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
- **Recursive shapes and cyclic negation:** suppose `sbom:VerifiedComponentShape` requires every `sbom:dependsOn` dependency to satisfy that same shape, or combines cyclic references with negation (`sh:not` in SHACL or `NOT` in ShEx).

  Under proposed recursive extensions to SHACL, such as assignment-based semantics ([Corman, Reutter, and Savković, 2018](https://doi.org/10.1007/978-3-030-00671-6_19)) and stable-model semantics ([Andreşel et al., 2020, *Stable Model Semantics for Recursive SHACL*](https://bia.unibz.it/esploro/outputs/conferenceProceeding/Stable-Model-Semantics-for-Recursive-SHACL/991006938875501241)), validating recursive shapes is **$\text{NP}$-complete** in data complexity (with no known polynomial worst-case algorithm), and unstratified cyclic negation (cycles that pass through negation) can yield zero consistent assignments or multiple conflicting ones.

W3C SHACL 1.0 Core leaves recursive shape semantics undefined. ShEx supports recursive validation only for **stratified** schemas, where shapes can be ordered into layers so no dependency cycle crosses a negation ([Boneva, Labra Gayo, and Prud'hommeaux, 2017](https://doi.org/10.1007/978-3-319-68288-4_7)), and prohibits dependency cycles that contain a negated reference.

Stratification alone does not guarantee polynomial time for general ShEx schemas, because non-deterministic regular bag expressions (patterns over unordered multisets of edges) and disjunctions stay $\text{NP}$-complete unless restricted to deterministic fragments.

## Write-time guards and release gates

Batch SHACL or ShEx audits catch broken triples only after downstream queries and curation tools have already read them. Running validation on the write path stops invalid triples before they land:

- **Write-time guards:** check shapes incrementally on the affected neighborhood of each update before commit, rejecting invalid writes immediately while optionally grandfathering existing violations during migrations.
- **Protected branch gates:** combine SHACL or ShEx suites, OWL consistency and unsatisfiability checks, and regression SPARQL queries on staging branches so ontology edits, shapes, and data merge together only when all checks pass.

Across the full release pipeline, RDF 1.2 stores the supply-chain knowledge base, advisory feed, and disclosure provenance; SPARQL queries and updates them atomically; OWL 2 RL derives `sbom:AffectedArtifact` with inspectable proofs; and SHACL or ShEx write guards block missing SPDX licenses and security review tickets on asserted and inferred classes.

## In Sparkles

Sparkles validates local stores and live HTTP datasets against SHACL Turtle, SHACL Compact Syntax (`.shaclc`), and ShEx schemas with shape maps. Save the supply-chain ontology Turtle block from [Vocabularies, RDFS, and OWL](vocabularies-and-ontologies.md) as `sbom-ontology.ttl`. Load it into the `./sbom-book` store created in [Graphs, IRIs, and triples](rdf-graphs.md). Materialize OWL 2 RL inferences across the default graph and `sbom:advisory-feed` so `sbom:AffectedArtifactShape` has focus nodes, then validate the entailed graph.

```sh
sparkles load --store ./sbom-book sbom-ontology.ttl
sparkles graph reason run --store ./sbom-book --profile owl-rl \
  --data-graph default \
  --data-graph 'https://example.org/sbom#advisory-feed'
sparkles graph validate shacl --store ./sbom-book --shapes sbom-shapes.ttl --format text
```

Plain-text output from the CLI renderer (blank-node IDs depend on parse order):

```text
conforms: false (1 results)
Violation[SHACL]
  --> sbom:auth-proxy
   |
   | constraint  sh:MinCountConstraintComponent
   |      shape  _:b2
   |       path  sbom:reviewTicket
   |    message  Every affected release artifact needs a security review ticket.
   |      trace  sbom:auth-proxy ──sbom:reviewTicket──▶ (missing)  ✗ sh:MinCountConstraintComponent
```

Run the corresponding ShEx check over inferred `sbom:AffectedArtifact` instances with an inline shape map (pair `{FOCUS a sbom:ReleaseArtifact}@sbom:ReleaseArtifactShape` to check license fields and nested dependency shapes):

```sh
sparkles graph validate shex --store ./sbom-book \
  --schema sbom-schema.shex \
  --shape-map '{FOCUS a sbom:AffectedArtifact}@sbom:AffectedArtifactShape'
```

Sparkles also enforces SHACL and ShEx schemas as incremental write-time guards (returning [HTTP 422 Unprocessable Content](https://www.rfc-editor.org/rfc/rfc9110.html#status.422) on violation), compiles OWL-derived constraints into closed-world guards, and ships a multi-shape demo in `docs/demo/network.shex` and `docs/demo/network.smap`. See [SHACL, ShEx, and write guards](../features/validation-and-guards.md).

In the browser UI, the Dataset **Validate** panel runs SHACL and ShEx schemas alongside OWL 2 RL consistency checks:

![Dataset Validate panel with SHACL and ShEx tabs showing nonconformant shape-map validation results beside OWL 2 RL consistency checks](../images/validate.png)

The Explore validation overlay highlights SHACL violations directly on graph nodes with guard-checked fix previews:

![Explore graph validation overlay showing SHACL violation badges, severity legend, and a guard-checked fix preview](../images/validation-overlay.png)

Continue to [Ontology alignment](ontology-alignment.md) to connect independently authored vocabularies with upper ontologies, mapping standards, locality modules, and governed release workflows, or jump ahead to [Applied use cases](use-cases/README.md).

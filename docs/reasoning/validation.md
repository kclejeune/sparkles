---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, SHACL-AF and SPIN rules, ShEx 2.2 validation, incremental write guards, gate suites, and schema discovery.
---

# SHACL, ShEx, write guards, and schema discovery

Sparkles validates graphs and inferences in parallel with SHACL Core, SHACL-SPARQL, SHACL 1.2, and ShEx 2.2, executes SHACL-AF and SPIN rules, enforces write-time commit guards and protected-branch gate suites, and drafts starter shapes from exact graph schemas ([Reasoning](README.md)).

## Choosing a validation layer

Each validation layer fits a different point in the data lifecycle, from ad-hoc audits to commit and branch enforcement.

| Layer | Entry point | Behaviour |
|---|---|---|
| **Ad-hoc validation** | `POST /{ds}/shacl`, `POST /{ds}/shex`, `sparkles shacl\|shex validate` | Runs on-demand reports over asserted data and materialized inferences without blocking writes. |
| **Write-time commit guard** | `sparkles settings validation set`, `PUT /$/validation/{ds}`, `serve --validate` | Checks every candidate commit incrementally in `reject` or `warn` mode, with optional `--grandfather` baselines. |
| **Protected-branch gate suite** | `sparkles::gate` and branch protection settings | Enforces pinned SHACL shapes, ShEx schemas, SPARQL checks, and `chk:UnsatisfiableClassesCheck` OWL checks under finite budgets before branch merges. |

## SHACL

`sparkles-shacl` validates SHACL Core, SHACL-SPARQL, and SHACL 1.2 in parallel over asserted data and materialized inferences through `POST /{ds}/shacl?graph=default|union|<iri>` and `sparkles shacl validate` (supporting Turtle, N-Triples, RDF/XML, JSON-LD, JSON, and text reports). SHACL 1.2 support covers `sh:targetWhere`, list constraints (`sh:memberShape`, `sh:minListLength`, `sh:maxListLength`, `sh:uniqueMembers` with `sh:detail`), and `shnex:` node expressions in targets, parameters, `sh:deactivated`, `sh:values`, `sh:defaultValue`, and constraints.

SHACL Compact Syntax (`text/shaclc`, `.shaclc`, `.shc`) works across `POST /{ds}/shacl`, write guards, CLI, MCP (`validate_shacl`, `draft_shapes`), Python, and the web shapes editor ([API.md](../API.md#shacl-compact-syntax-shaclc)). `sparkles shacl parse` converts between SHACLC and RDF while refusing inexpressible triples by name, and `sparkles lint` and `POST /$/lint` lint shapes including embedded SPARQL queries ([USAGE.md](../USAGE.md#linting)).

```text
PREFIX ex: <http://example.com/ns#>

shape ex:PersonShape -> ex:Person {
  ex:name xsd:string [1..1] .
  ex:worksFor IRI ex:Company [0..*] .
}
```

```sh
curl -X POST 'http://localhost:3030/ds/shacl?graph=default' \
  -H 'Content-Type: text/shaclc' \
  --data-binary @shapes.shaclc

sparkles shacl validate --loc db --shapes shapes.shaclc --format text
```

## SHACL rules

The `shacl-af` reasoning profile materializes SHACL Advanced Features (`sh:TripleRule`, `sh:SPARQLRule`) and `spin:rule` queries ([API.md](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Rules evaluate on target nodes passing `sh:condition` (skipping deactivated shapes and rules) with 2017 and SHACL 1.2 `shnex:` expressions, grouped by ascending `sh:order` to fixpoint (`max-rounds`, default 100) or once per group (`mode=one-pass`). Embedded queries enforce SHACL-SPARQL pre-binding (refusing `VALUES`, `MINUS`, `SERVICE`, and `AS $this`), reserve 25% of remaining memory per round, and roll back minted terms on failure.

Named shapes graphs track staleness automatically. `spin:rule` requires an outer `CONSTRUCT` and translates `sp:text`, `sp:Construct`, and SPIN templates (`spin:Template`, `spin:ConstructTemplate` with `spl:Argument` defaults and inheritance; blank-node arguments are refused) binding `?this`. Fuseki `ja:reasonerURL sh:Rules`, `sh:shapesGraph`, and `tosh:maxIterations` map directly.

Maintained runs update local rules at affected nodes. They replay an order group when
its rules read farther, use SPIN or property functions, or depend on an absence that
the same group can change. Edits to a named SPIN call or its template hierarchy
trigger translation again. A later order can read an input graph change even when
the union stays the same. Dataset clauses, graph reads beyond the inputs and
volatile or unknown functions require a full run. The cache holds up to 64 orders
per program.

## ShEx

The default `shex` feature validates ShEx 2.2 schemas in ShExC, ShExJ, and ShExR across any RDF syntax, supporting `EXTENDS`, `ABSTRACT`, `EXTERNAL`, annotations, Test semantic actions, and inline, `--load-dir`, or outbound-policy HTTP imports ([API.md](../API.md#shex-validation)). Shape maps evaluate `{FOCUS p o}` and budgeted `SPARQL` selectors (without `SERVICE`) via stratified greatest-fixed-point typing, exposed at `POST /{ds}/shex` and `sparkles shex validate|parse`.

```sh
curl -X POST 'http://localhost:3030/ds/shex?graph=default' \
  -H 'Content-Type: application/json' \
  -d '{"schema":"PREFIX ex: <http://ex.org/> ex:PersonShape { ex:name . }","schemaFormat":"shexc","map":"{FOCUS a ex:Person}@ex:PersonShape"}'

sparkles shex validate --loc db --schema people.shex \
  --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
```

## Write-time validation

SHACL and ShEx write guards validate candidate commits through `sparkles settings validation status|set|disable` ([USAGE.md](../USAGE.md#managing-the-write-time-guard)), [the validation API](../API.md#write-time-validation), or `serve --validate`. Both guards can run together with independent modes and baselines in configured order.

```sh
sparkles settings validation set --loc db --mode reject --grandfather --shapes shapes.ttl
sparkles settings validation status --loc db --format json
```

```mermaid
flowchart TD
    write["Candidate Write State"] --> valid{"Config & digest valid?"}
    valid -->|"no"| failClosed["Refuse (Fail-Closed)"]
    valid -->|"yes"| local{"Localized?"}
    local -->|"yes"| inc["Incremental Check"]
    local -->|"no / shapes changed"| full["Full Validation"]
    inc --> baseline{"Grandfather?"}
    full --> baseline
    baseline -->|"yes"| added["New violations"]
    baseline -->|"no"| allResults["All violations"]
    added --> viol{"Count > 0?"}
    allResults --> viol
    viol -->|"no"| commit["Commit"]
    viol -->|"yes"| mode{"Mode"}
    mode -->|"reject"| reject["HTTP 422"]
    mode -->|"warn"| warn["Commit & warn"]
```

With `--grandfather`, unrelated edits commit cleanly when an existing person lacks a label, while adding a second unlabeled person fails in `reject` mode or logs a warning in `warn` mode.

The SHACL guard follows recursive references through both versions of the graph.
A disconnected SPARQL pattern such as `ex:config ex:limit ?n` invalidates all targets
of its shape when the limit changes. A write to another subject's limit leaves that
pattern unchanged. Explicit `GRAPH` reads retain full checks for the affected
shape, including on writes outside the configured data graphs.

Guards fail closed when a schema cannot load, localize affected focus nodes and typings on ordinary writes, and fall back to full validation on shape edits, unlocalizable predicates, or wide impact. Copied ShEx schemas verify digests before install or reuse, and local `--no-validate` writes flag the individual commit as `unvalidated`. Validation emits `sparkles_validation_*` metrics, access logs, and `sparkles stats` entries. Shape forms edit nested blank nodes, SHACL 1.2 lists, and `sh:or`/`sh:xone` atomically ([nested forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)), while Explore badges violations and previews dry-run fixes ([USAGE.md](../USAGE.md#the-validation-overlay)).

The ShEx guard scans readers in the states before and after a write. Each distinct
node occupies one slot, while every scanned edge counts against the walk limit.
Exhausting either allowance triggers full validation. Cancellation, a deadline or a
refused allocation stops the write. Typing counts repeated dependencies on the same
pair once per reader and checks the forward and reverse offsets before allocation.

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../images/validation-overlay.png)

## Gate suite validation

`sparkles::gate` validates candidate branch changes against pinned or inline SHACL shapes, ShEx schemas, standalone SPARQL checks, and `chk:UnsatisfiableClassesCheck` OWL terminology checks ([API.md](../API.md#required-gate-suites)).

- `chk:LintCheck` lints pinned stored queries or the target shapes graph’s `sh:select` and `sh:ask` strings. [Merge previews](../API.md#required-gate-suites) report blocking and advisory findings before publication.
- Embedded SHACL queries read only the candidate default graph (refusing `GRAPH`, `FROM`, `FROM NAMED`, and `SERVICE`), and gate ShEx refuses `SERVICE`, semantic actions, and fixed blank-node selectors.
- `chk:UnsatisfiableClassesCheck` runs through the gate entry point over the fail-closed OWL terminology reader, refusing unmapped structural constructors and normalizing repeated operands uniformly.
- Protected branches require pinned suites under the writer lock and finite budgets unless an admin overrides exact branch heads. Gate runs enforce the earliest deadline across all phases, bound rows, memory, and diagnostics, exclude inferences on asserted-only checks, and record a merge-commit run receipt marked stale when the suite, shapes, or queries change.

## Schema discovery and drafted shapes

Sparkles computes exact per-graph schemas incrementally and drafts starter SHACL or ShEx shapes from observed data.

- `GET /$/schema/{ds}`, `sparkles schema`, and `sparkles::schema` count classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, maximum multiplicity, `subClassOf` roots and cycles, and `detail=subjectClasses` separately from RDFS/OWL declarations ([API.md](../API.md#constraints-layer)). RDF `Accept` headers or `--format void|turtle` emit VoID descriptions.
- `/$/schema/{ds}/profiles` (`--profiles`, MCP `describe_schema`) pairs classes with SHACL rules and Manchester axioms ([API.md](../API.md#class-profiles)), and `/$/schema/{ds}/diff` (`--diff`, MCP `diff_schema`) compares schema states ([API.md](../API.md#schema-reports-from-statistics)). `GET /$/schema/{ds}/shapes`, `--draft-shapes`, and MCP `draft_shapes` draft SHACL or ShEx shapes covering cardinalities, node kinds, datatypes, `sh:class`, `sh:in`, languages, patterns, ranges, inverses, one-hop blank nodes, and optional `sh:closed` ([API.md](../API.md#drafted-shapes)).

```sh
curl 'http://localhost:3030/$/schema/ds/shapes?format=shaclc'

sparkles schema --loc db --draft-shapes --support 0.95 --closed > shapes.ttl
sparkles schema --loc db --draft-shapes --format shaclc > shapes.shaclc
```

Cursor pagination pins one snapshot, budgets fail without truncating, reports update incrementally, and datasets over 10 million quads ground Ask from index statistics.

---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, SHACL-AF and SPIN rules, ShEx 2.2 validation, incremental write guards, gate suites, and schema discovery.
---

# SHACL, ShEx, write guards, and schema discovery

Sparkles validates graphs and inferences in parallel with SHACL Core, SHACL-SPARQL, SHACL 1.2, and ShEx 2.2. It also runs SHACL-AF and SPIN rules, enforces write-time commit guards and protected-branch gate suites, and drafts starter shapes from exact graph schemas ([Reasoning and validation](README.md)).

## Choosing a validation layer

Each validation layer operates at a different point in the data lifecycle, from ad-hoc audits to commit and branch enforcement.

| Layer | Entry point | Behaviour |
|---|---|---|
| Ad-hoc validation | HTTP validation routes or CLI `shacl` and `shex` commands. | Runs on-demand reports over asserted data and materialized inferences without blocking writes. |
| Write-time commit guard | Settings validation CLI, HTTP validation API, or server startup flag. | Checks every candidate commit incrementally in `reject` or `warn` mode, with optional baseline grandfathering. |
| Protected-branch gate suite | Branch protection settings and `sparkles::gate`. | Enforces pinned SHACL shapes, ShEx schemas, SPARQL checks, and OWL unsatisfiability checks before branch merges. |

## Validation languages

Sparkles supports SHACL constraints, SHACL and SPIN rules, and ShEx 2.2 schemas. See the [CLI reference](../reference/cli.md) and [HTTP API reference](../reference/http-api.md) for full option inventories.

### SHACL

Sparkles validates SHACL Core, SHACL-SPARQL, and SHACL 1.2 in parallel over asserted data and materialized inferences through HTTP and CLI routes. Reports serialize as Turtle, N-Triples, RDF/XML, JSON-LD, JSON, and plain text. SHACL 1.2 coverage includes `sh:targetWhere`, list constraints (member shapes, minimum and maximum list length, and `sh:uniqueMembers` reporting duplicates via `sh:detail`), and `shnex:` node expressions in targets, parameters, deactivation, inferred values, defaults, and constraints.

SHACL Compact Syntax (`text/shaclc`, `.shaclc`, `.shc`) works across HTTP validation, write guards, CLI, MCP (`validate_shacl`, `draft_shapes`), Python, and the web shapes editor ([SHACLC API](../API.md#shacl-compact-syntax-shaclc)). Shape parsing converts between SHACLC and RDF while refusing inexpressible triples by name. Linting checks shapes and embedded SPARQL queries through both CLI and HTTP ([linting guide](../USAGE.md#linting)).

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

![Workbench SHACL shapes editor displaying PersonShape and an EmployerShape sequence path with commit preview controls](../images/shape-editor.png)

### SHACL rules

The `shacl-af` reasoning profile materializes SHACL Advanced Features (`sh:TripleRule`, `sh:SPARQLRule`) and `spin:rule` queries ([input graphs API](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Rules evaluate on target nodes passing their condition, skipping deactivated shapes and rules. Both 2017 expressions and SHACL 1.2 `shnex:` expressions are supported. Rules run in ascending `sh:order` groups to fixpoint (defaulting to 100 rounds) or once per group in one-pass mode.

Embedded queries enforce SHACL-SPARQL pre-binding, refusing `VALUES`, `MINUS`, `SERVICE`, and `AS $this`. Each round reserves 25% of remaining memory and rolls back minted terms on failure.

Named shapes graphs track staleness automatically. SPIN rules require an outer `CONSTRUCT` query and translate text queries, structured constructs, and SPIN templates (with argument defaults and inheritance; blank-node arguments are refused), binding `?this`. Fuseki configuration terms for `sh:Rules`, shapes graphs, and maximum iterations map directly.

Maintained runs update local rules at affected nodes. An order group replays when its rules read farther, use SPIN or property functions, or depend on an absence that the same group can change. Edits to a named SPIN call or its template hierarchy trigger translation again. A later order can read an input graph change even when the union stays the same. Dataset clauses, graph reads beyond the inputs, and volatile or unknown functions require a full run. The cache retains up to 64 orders per program.

### ShEx

With the default `shex` feature, Sparkles validates ShEx 2.2 schemas in ShExC, ShExJ, and ShExR across any RDF syntax ([ShEx API](../API.md#shex-validation)). Supported features include shape extension (`EXTENDS`), abstract and external shapes, annotations, Test semantic actions, and inline, local-directory, or outbound-policy HTTP imports. Shape maps evaluate focus-pattern and budgeted `SPARQL` selectors (without `SERVICE`) using stratified greatest-fixed-point typing, exposed through HTTP and CLI validation and parsing commands.

```sh
curl -X POST 'http://localhost:3030/ds/shex?graph=default' \
  -H 'Content-Type: application/json' \
  -d '{"schema":"PREFIX ex: <http://ex.org/> ex:PersonShape { ex:name . }","schemaFormat":"shexc","map":"{FOCUS a ex:Person}@ex:PersonShape"}'

sparkles shex validate --loc db --schema people.shex \
  --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
```

## Write-time validation

SHACL and ShEx write guards check candidate commits through dataset settings ([guard management](../USAGE.md#managing-the-write-time-guard)), the [write-time validation API](../API.md#write-time-validation), or server startup flags. Both guards can run together in configured order with independent modes and baselines.

```sh
sparkles settings validation set --loc db --mode reject --grandfather --shapes shapes.ttl
sparkles settings validation status --loc db --format json
```

How does the write guard decide whether to run an incremental check or fall back to full validation before admitting a commit?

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

Grandfathering baselines existing violations so unrelated edits commit cleanly when an existing person lacks a label. Adding a second unlabeled person fails in `reject` mode or logs a warning in `warn` mode.

The SHACL guard follows recursive references through both versions of the graph. A disconnected SPARQL pattern such as `ex:config ex:limit ?n` invalidates all targets of its shape when the limit changes, while a write to another subject's limit leaves that pattern unchanged. Explicit `GRAPH` reads retain full checks for the affected shape, including on writes outside the configured data graphs.

Guards fail closed when a schema cannot load, localize affected focus nodes and typings on ordinary writes, and fall back to full validation on shape edits, unlocalizable predicates, or wide impact. Copied ShEx schemas verify digests before install or reuse. Skipping validation on a local write flags that commit as `unvalidated`. Validation emits `sparkles_validation_*` metrics, access logs, and stats entries. Shape forms edit nested blank nodes, SHACL 1.2 lists, and alternatives atomically ([nested forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)), while Explore badges violations and previews dry-run fixes ([validation overlay](../USAGE.md#the-validation-overlay)).

The ShEx guard scans readers in the states before and after a write. Each distinct node occupies one slot, and every scanned edge counts against the walk limit. Exhausting either allowance triggers full validation. Cancellation, a deadline, or a refused allocation stops the write. Typing counts repeated dependencies on the same pair once per reader and checks forward and reverse offsets before allocation.

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../images/validation-overlay.png)

## Gate suite validation

Gate suites check candidate branch changes against pinned or inline SHACL shapes, ShEx schemas, standalone SPARQL checks, and `chk:UnsatisfiableClassesCheck` OWL terminology checks ([gate suites API](../API.md#required-gate-suites)).

- **Linting and merge previews:** `chk:LintCheck` lints pinned stored queries or the target shapes graph's `sh:select` and `sh:ask` strings. Merge previews report blocking and advisory findings before publication.
- **Query and ShEx restrictions:** embedded SHACL queries read only the candidate default graph, refusing `GRAPH`, `FROM`, and `FROM NAMED`. Both embedded SHACL queries and gate ShEx refuse `SERVICE`, and gate ShEx also refuses semantic actions and fixed blank-node selectors.
- **OWL checks:** unsatisfiability checks run through the gate entry point over the fail-closed OWL terminology reader, refusing unmapped structural constructors and normalizing repeated operands uniformly.
- **Budgets and receipts:** protected branches require pinned suites under the writer lock and finite budgets unless an admin overrides exact branch heads. Runs enforce the earliest deadline across all phases, bound rows, memory, and diagnostics, exclude inferences on asserted-only checks, and record a merge-commit run receipt marked stale when the suite, shapes, or queries change.

## Schema discovery and drafted shapes

Sparkles computes exact per-graph schemas incrementally and drafts starter SHACL or ShEx shapes from observed data.

- **Exact schema reports:** the schema API and CLI count classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, maximum multiplicity, and subclass roots and cycles separately from RDFS and OWL declarations, with `detail=subjectClasses` listing each predicate's subject classes ([constraints layer API](../API.md#constraints-layer)). RDF `Accept` headers or Turtle/VoID output emit VoID descriptions.
- **Profiles and diffs:** class profiles pair classes with SHACL rules and Manchester axioms ([class profiles API](../API.md#class-profiles)), and schema diffs compare schema states ([schema reports API](../API.md#schema-reports-from-statistics)).
- **Drafted shapes:** shape drafting emits starter SHACL or ShEx covering cardinalities, node kinds, datatypes, class membership, allowed-value lists, languages, patterns, ranges, inverses, one-hop blank nodes, and optional closed shapes ([drafted shapes API](../API.md#drafted-shapes)).

```sh
curl 'http://localhost:3030/$/schema/ds/shapes?format=shaclc'

sparkles schema --loc db --draft-shapes --support 0.95 --closed > shapes.ttl
sparkles schema --loc db --draft-shapes --format shaclc > shapes.shaclc
```

![Explore Schema tab listing observed classes, undeclared types, and the Person property profile with Draft shapes](../images/schema.png)

Cursor pagination pins one snapshot, budgets fail without truncating, reports update incrementally, and datasets over 10 million quads ground Ask from index statistics.

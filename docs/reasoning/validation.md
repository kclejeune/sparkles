---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, SHACL-AF and SPIN rules, ShEx 2.2 validation, incremental write guards, gate suites, and schema discovery.
---

# SHACL, ShEx, write guards, and schema discovery

Sparkles validates RDF graphs and materialized inferences in parallel with SHACL Core, SHACL-SPARQL, SHACL 1.2, and ShEx 2.2, executes SHACL-AF and SPIN rules, guards commits incrementally at write time, enforces pinned gate suites on protected branches, and discovers exact graph schemas to draft starter shapes. Return to [Reasoning and validation](README.md) for rule-based reasoning.

## SHACL

`sparkles-shacl` validates SHACL Core, SHACL-SPARQL, and SHACL 1.2 in parallel over the quad indexes, covering asserted data and materialized inferences via Fuseki's `/{ds}/shacl` (`graph=default|union|<iri>`) and `sparkles shacl validate` (returning Turtle, N-Triples, RDF/XML, JSON-LD, JSON, or text).

SHACL 1.2 support covers `sh:targetWhere`, list constraints (`sh:memberShape`, `sh:minListLength`, `sh:maxListLength`, `sh:uniqueMembers` with `sh:detail`), and `shnex:` node expressions in targets, parameters, `sh:deactivated`, `sh:values`, `sh:defaultValue`, and constraints. SHACL Compact Syntax (`text/shaclc`, [G03](../specs/G03-shaclc.md)) works across `/{ds}/shacl`, write guards, CLI, MCP (`validate_shacl`, `draft_shapes`), Python, and the web UI shapes editor, and `sparkles shacl parse` converts between SHACLC and RDF while refusing inexpressible triples by name ([API.md](../API.md#shacl-compact-syntax-shaclc)).

`sparkles lint`, `POST /$/lint`, MCP `lint`, and the shapes editor lint Turtle, TriG, JSON-LD, and SHACLC shapes, validating embedded SPARQL in `sh:select`, `sh:ask`, `sh:construct`, and `sh:update` using `sh:declare` prefixes and pre-bound SHACL variables ([USAGE.md](../USAGE.md#linting)).

## SHACL rules

The `shacl-af` profile materializes SHACL Advanced Features (`sh:TripleRule` and `sh:SPARQLRule`, passing TopBraid's rule tests) alongside `spin:rule` queries ([API.md](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Rules evaluate over shape target nodes passing all `sh:condition` shapes (ignoring deactivated shapes and rules), supporting 2017 node expressions and SHACL 1.2 `shnex:` expressions. Execution groups rules by ascending shape and rule `sh:order`, running either to a fixed point (`max-rounds`, default 100) or once per group (`mode=one-pass`, matching TopBraid). Queries enforce SHACL-SPARQL pre-binding rules (refusing `VALUES`, `MINUS`, `SERVICE`, and `AS $this`), reserve one quarter of remaining memory per round, and roll back minted vocabulary terms on failure before commit.

Named shapes graphs passed on the profile string are tracked for staleness, and derived facts use ~450 bytes each in the rule-read view alongside derived storage. `spin:rule` queries require an outer `CONSTRUCT` and translate from `sp:text`, SPIN RDF syntax (`sp:Construct`), and SPIN templates (`spin:Template`, `spin:ConstructTemplate` with `spl:Argument` defaults and inheritance; blank-node template arguments are refused) with `?this` bound per class instance. Fuseki configurations using `ja:reasonerURL sh:Rules`, `sh:shapesGraph`, and `tosh:maxIterations` map directly to `shacl-af`.

## ShEx

`sparkles-shex` validates ShEx 2.2 (cargo feature `shex`, enabled by default; [G02](../specs/G02-shex/SPEC.md)) across ShExC, ShExJ, and ShExR in any supported RDF syntax. It supports `EXTENDS`, `ABSTRACT`, `EXTERNAL`, annotations, Test semantic actions, and inline, `--load-dir`, or outbound-policy HTTP imports ([API.md](../API.md#shex-validation)). Compact and JSON shape maps evaluate `{FOCUS p o}` and budgeted `SPARQL` selectors (without `SERVICE`) using stratified greatest-fixed-point typing for recursion and negation. Validation is exposed via `POST /{ds}/shex` (JSON, ShapeMap JSON, compact, or text) and `sparkles shex validate|parse` with Jena-compatible flags.

![The dataset Validate panel running a ShEx schema and shape map against the default graph with nonconformant node details beside OWL 2 RL consistency checks](../images/validate.png)

## Write-time validation

SHACL and ShEx write guards validate the candidate state a write would commit. Configure local databases with `sparkles settings validation status|set|disable` ([local CLI examples](../USAGE.md#managing-the-write-time-guard)) or configure server guards via [the validation API](../API.md#write-time-validation) and `serve --validate`. Both guards may run together, each carrying its own mode and baseline while preserving configuration order in combined reports.

```mermaid
flowchart TD
    write["Candidate Write State"] --> valid{"Guard config and schema digest valid?"}
    valid -->|"no"| failClosed["Refuse Write (Fail-Closed)"]
    valid -->|"yes"| local{"Affected focus nodes or typings localized?"}
    local -->|"yes"| inc["Incremental SHACL and ShEx Check"]
    local -->|"no, or shapes changed"| full["Full Graph Validation"]
    inc --> baseline{"Grandfather existing violations?"}
    full --> baseline
    baseline -->|"yes"| added["Count new violations"]
    baseline -->|"no"| allResults["Count all violations"]
    added --> viol{"Any counted violations?"}
    allResults --> viol
    viol -->|"no"| commit["Commit write"]
    viol -->|"yes"| mode{"Guard mode"}
    mode -->|"reject"| reject["Refuse with HTTP 422"]
    mode -->|"warn"| warn["Commit and report findings"]
```

For example, suppose one person already lacks a required label. With
`--grandfather`, an unrelated edit passes. Adding a second person without a label
introduces a violation. The guard refuses that write in `reject` mode and records
a warning in `warn` mode.

| Guard aspect | Behavior |
|---|---|
| Local validation | Set the baseline with `--grandfather` and choose `--mode reject` or `--mode warn`. A failed schema load blocks writes. Local `--no-validate` marks writes `unvalidated`. |
| Incremental checks and digests | Standalone guards store counts in `validation-status.json`, skip unrelated writes, localize affected SHACL focus nodes or ShEx typings, and fall back to full validation when shapes change, computed predicates cannot localize, or impact is large. Copied ShEx schemas verify their digest before install or reuse. |
| Metrics and browser editing | Metrics and timings appear in `sparkles_validation_*`, access logs, and `sparkles stats`. Shape-driven UI forms edit nested blank-node children, SHACL 1.2 lists, and `sh:or`/`sh:xone` alternatives in one guarded commit ([nested forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)). |

In Explore, the validation overlay badges SHACL and ShEx violations directly on graph nodes and previews dry-run fixes against the active write guard ([USAGE.md](../USAGE.md#the-validation-overlay)).

![The resource explorer with SHACL violation badges on drawn nodes, the severity legend and a suggested-fix preview checked against the write-time guard](../images/validation-overlay.png)

## Gate suite validation

The Rust gate runner (`sparkles::gate`) validates candidate changes against pre-change pinned or inline SHACL shapes, ShEx schemas, and standalone SPARQL checks ([C31](../specs/C31-checks-and-protected-merges/SPEC.md#outcome)).

| Property | Guarantees |
|---|---|
| Strict isolation | Embedded SHACL queries read only the candidate default graph (refusing `GRAPH`, `FROM`, `FROM NAMED`, and `SERVICE`), and gate ShEx schemas refuse `SERVICE`, semantic actions, and fixed blank-node selectors. |
| Protected branch merges | Protected branches require pinned gate suites on every merge under the writer lock and finite budgets, refusing failures unless an administrator overrides exact branch heads ([API.md](../API.md#required-gate-suites)). |
| Deadlines, budgets, and audit trail | Enforces the earliest deadline across parsing, compilation, scanning, and probing, bounds rows, memory, and diagnostics, excludes materialized inferences on asserted-only checks, and writes a run record into the merge commit (marked stale if the suite, shapes graph, or pinned query changes). |

## Schema discovery and drafted shapes

| Capability | Behavior and interfaces |
|---|---|
| Exact schema reports and VoID | `GET /$/schema/{ds}`, `sparkles schema`, and `sparkles::schema` count exact per-graph classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, max multiplicity, `subClassOf` roots and cycles, and `detail=subjectClasses`, separate from RDFS/OWL declarations ([C02](../specs/C02-schema-discovery.md), [API.md](../API.md#constraints-layer)). RDF `Accept` headers or `--format void` or `--format turtle` emit VoID descriptions. |
| Constraints layer, profiles, and diffs | Pairs each class with active SHACL rules and Manchester-rendered anonymous axioms. `/$/schema/{ds}/profiles` (`--profiles`, MCP `describe_schema`) summarizes incoming and outgoing predicates ([API.md](../API.md#class-profiles)), and `/$/schema/{ds}/diff` (`--diff`, MCP `diff_schema`) compares states ([API.md](../API.md#schema-reports-from-statistics)). |
| Shape drafting | `GET /$/schema/{ds}/shapes`, `sparkles schema --draft-shapes`, and MCP `draft_shapes` draft SHACL or ShEx shapes (with query shape maps) from caller-visible profiles using cardinalities, node kinds, datatypes, `sh:class`, `sh:in`, languages, patterns, ranges, inverse shapes, 1-hop blank-node paths, and optional `sh:closed` above a support threshold ([API.md](../API.md#drafted-shapes)). |

Cursor pagination on schema endpoints pins one snapshot, budgets fail instead of truncating, reports update incrementally after writes, and datasets above 10M quads ground Ask from index statistics.

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

| Area | Current limitation | Roadmap |
|---|---|---|
| SHACL-AF incremental maintenance | `shacl-af` updates always recompute in full per focus node without query-time reasoning, explanations, or witnesses. | [Items 837, 958](../ROADMAP.md) |
| Write-time guards and endpoints | Recursive SHACL shapes and unanchored SHACL-SPARQL constraints validate in full on every write. Only a standalone ShEx guard with a copied schema restores its cached typing after a clean shutdown, and validation endpoints refuse graph- or triple-restricted callers. | [Items 75, 78](../ROADMAP.md) |

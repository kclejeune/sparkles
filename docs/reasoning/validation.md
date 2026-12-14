---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, SHACL-AF and SPIN rules, ShEx 2.2 validation, incremental write guards, gate suites, and schema discovery.
---

# SHACL, ShEx, write guards, and schema discovery

Sparkles validates graphs and inferences in parallel with SHACL Core/SPARQL/1.2 and ShEx 2.2, runs SHACL-AF and SPIN rules, guards commits incrementally, enforces protected-branch gate suites, and drafts shapes from exact graph schemas ([Reasoning](README.md)).

## SHACL

`sparkles-shacl` validates SHACL Core, SHACL-SPARQL, and SHACL 1.2 in parallel over asserted data and materialized inferences via `/{ds}/shacl` (`graph=default|union|<iri>`) and `sparkles shacl validate` (Turtle, N-Triples, RDF/XML, JSON-LD, JSON, text).

- SHACL 1.2 adds `sh:targetWhere`, list constraints (`sh:memberShape`, `sh:minListLength`, `sh:maxListLength`, `sh:uniqueMembers` with `sh:detail`), and `shnex:` node expressions in targets, parameters, `sh:deactivated`, `sh:values`, `sh:defaultValue`, and constraints.
- [SHACL Compact Syntax](../specs/G03-shaclc.md) (`text/shaclc`) works in `/{ds}/shacl`, write guards, CLI, MCP (`validate_shacl`, `draft_shapes`), Python, and the web shapes editor, and `sparkles shacl parse` converts between SHACLC and RDF while refusing inexpressible triples by name ([API.md](../API.md#shacl-compact-syntax-shaclc)).
- `sparkles lint`, `POST /$/lint`, MCP `lint`, and the shapes editor lint Turtle, TriG, JSON-LD, and SHACLC shapes including embedded `sh:select`, `ask`, `construct`, and `update` queries with `sh:declare` prefixes ([USAGE.md](../USAGE.md#linting)).

## SHACL rules

`shacl-af` materializes SHACL Advanced Features (`sh:TripleRule`, `sh:SPARQLRule`, passing TopBraid's suite) and `spin:rule` queries ([API.md](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Rules run on target nodes passing `sh:condition` (skipping deactivated shapes/rules) with 2017 and SHACL 1.2 `shnex:` expressions, grouped by ascending `sh:order` to fixpoint (`max-rounds`, default 100) or once per group (`mode=one-pass`). Queries enforce SHACL-SPARQL pre-binding (refusing `VALUES`, `MINUS`, `SERVICE`, `AS $this`), reserve 25% of remaining memory per round, and roll back minted terms on failure.

Named shapes graphs track staleness; derived facts use ~450 bytes in the rule-read view. `spin:rule` requires outer `CONSTRUCT` and translates `sp:text`, `sp:Construct`, and SPIN templates (`spin:Template`, `spin:ConstructTemplate` with `spl:Argument` defaults/inheritance; blank-node arguments refused) binding `?this`. Fuseki `ja:reasonerURL sh:Rules`, `sh:shapesGraph`, and `tosh:maxIterations` map directly.

## ShEx

The default `shex` feature validates [ShEx 2.2](../specs/G02-shex/SPEC.md) across ShExC, ShExJ, and ShExR in any RDF syntax, supporting `EXTENDS`, `ABSTRACT`, `EXTERNAL`, annotations, Test semantic actions, and inline, `--load-dir`, or outbound-policy HTTP imports ([API.md](../API.md#shex-validation)). Shape maps evaluate `{FOCUS p o}` and budgeted `SPARQL` selectors (no `SERVICE`) via stratified greatest-fixed-point typing. Exposed at `POST /{ds}/shex` (JSON, ShapeMap JSON, compact, text) and `sparkles shex validate|parse`.

## Write-time validation

SHACL and ShEx write guards validate candidate commits via `sparkles settings validation status|set|disable` ([USAGE.md](../USAGE.md#managing-the-write-time-guard)), [the validation API](../API.md#write-time-validation), or `serve --validate`. Both guards can run together with independent modes and baselines in configured order.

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

With `--grandfather`, unrelated edits pass when an existing person lacks a label, while adding a second unlabeled person fails in `reject` mode or warns in `warn` mode.

- Failed schema loads block writes, and local `--no-validate` marks writes `unvalidated`. Standalone guards store counts in `validation-status.json`, skip unrelated writes, localize affected focus nodes and typings, and fall back to full checks on shape edits, unlocalizable predicates, or wide impact. Copied ShEx schemas verify digests before install or reuse.
- Validation emits `sparkles_validation_*` metrics, access logs, and `sparkles stats` entries. Shape forms edit nested blank nodes, SHACL 1.2 lists, and `sh:or`/`sh:xone` atomically ([nested forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)), and Explore badges violations while previewing dry-run fixes ([USAGE.md](../USAGE.md#the-validation-overlay)).

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../images/validation-overlay.png)

## Gate suite validation

`sparkles::gate` validates candidate changes against pinned or inline SHACL shapes, ShEx schemas, and standalone SPARQL checks ([spec](../specs/C31-checks-and-protected-merges/SPEC.md#outcome)).

- Embedded SHACL queries read only the candidate default graph (refusing `GRAPH`, `FROM`, `FROM NAMED`, and `SERVICE`), and gate ShEx refuses `SERVICE`, semantic actions, and fixed blank-node selectors.
- Protected branches require pinned suites under the writer lock and finite budgets unless an admin overrides exact branch heads ([API.md](../API.md#required-gate-suites)). Gate runs enforce the earliest deadline across all phases, bound rows, memory, and diagnostics, exclude inferences on asserted-only checks, and write a merge-commit run record (marked stale on suite, shape, or query changes).

## Schema discovery and drafted shapes

Sparkles computes exact per-graph schemas incrementally and drafts starter SHACL or ShEx shapes.

- `GET /$/schema/{ds}`, `sparkles schema`, and `sparkles::schema` count classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, max multiplicity, `subClassOf` roots and cycles, and `detail=subjectClasses` separately from RDFS/OWL declarations ([spec](../specs/C02-schema-discovery.md), [API.md](../API.md#constraints-layer)); RDF `Accept` headers or `--format void` or `turtle` emit VoID.
- Class profiles pair classes with SHACL rules and Manchester axioms via `/$/schema/{ds}/profiles` (`--profiles`, MCP `describe_schema`; [API.md](../API.md#class-profiles)), while `/$/schema/{ds}/diff` (`--diff`, MCP `diff_schema`; [API.md](../API.md#schema-reports-from-statistics)) compares states. `GET /$/schema/{ds}/shapes`, `--draft-shapes`, and MCP `draft_shapes` draft SHACL or ShEx shapes from visible profiles (cardinalities, node kinds, datatypes, `sh:class`, `sh:in`, languages, patterns, ranges, inverses, 1-hop blank nodes, and optional `sh:closed`; [API.md](../API.md#drafted-shapes)).

Cursor pagination pins one snapshot, budgets fail without truncating, reports update incrementally, and datasets >10M quads ground Ask from index stats.

## Known gaps

- `shacl-af` updates recompute each focus node in full and lack query-time reasoning, explanations, and witnesses.
- Recursive SHACL shapes and unanchored SHACL-SPARQL constraints force full checks per write, and only standalone ShEx guards with copied schemas restore cached typing after clean shutdown. Validation endpoints refuse callers with graph or triple restrictions.

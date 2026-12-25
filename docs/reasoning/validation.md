---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, SHACL-AF and SPIN rules, ShEx 2.2 validation, incremental write guards, gate suites, and schema discovery.
---

# SHACL, ShEx, write guards, and schema discovery

Bad triples are costly to repair after they propagate into queries and inferences. Sparkles validates graphs and derived facts in parallel with SHACL Core, SHACL-SPARQL, SHACL 1.2, and ShEx 2.2, runs SHACL-AF and SPIN rules, enforces commit guards and branch gates, and drafts starter shapes from observed schemas ([Reasoning and validation](README.md)).

## Choosing a validation layer

Each layer checks data at a different point between ad-hoc inspection and branch merge.

```mermaid
flowchart TD
    adhoc["Ad-hoc audit (HTTP or CLI)"] --> report["Validation report only"]
    write["Candidate commit"] --> guard["Write-time commit guard"]
    guard --> decision["Commit, warn, or HTTP 422"]
    merge["Branch merge"] --> gate["Protected-branch gate"]
    gate --> receipt["Pass or block with receipt"]
```

| Layer | Entry point | Behavior |
|---|---|---|
| Ad-hoc validation | HTTP routes or CLI `shacl` and `shex`. | Reports over asserted data and materialized inferences without blocking writes. |
| Write-time commit guard | Settings CLI, HTTP validation API, or startup flag. | Checks candidate commits incrementally in `reject` or `warn` mode with optional grandfathering. |
| Protected-branch gate suite | Branch protection settings and `sparkles::gate`. | Enforces pinned SHACL, ShEx, SPARQL, and OWL unsatisfiability checks before merges. |

To inspect a SHACL shape without CLI setup, start `sparkles serve` and open [http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo) (source builds need the optional UI build). The preset includes a `NamedClassLabelShape` graph flagging unlabeled classes.

## Validation languages

Sparkles runs SHACL constraints, SHACL and SPIN rules, and ShEx 2.2 schemas ([CLI reference](../reference/cli.md), [HTTP API](../reference/http-api.md)).

### SHACL

SHACL Core, SHACL-SPARQL, and SHACL 1.2 validate asserted data and materialized inferences in parallel, serializing reports as Turtle, N-Triples, RDF/XML, JSON-LD, JSON, and text. SHACL 1.2 supports target-where filters, list constraints with duplicate details, and `shnex:` node expressions across targets, parameters, deactivation, inferred values, defaults, and constraints.

SHACL Compact Syntax (`text/shaclc`, `.shaclc`, `.shc`) works across HTTP, write guards, CLI, MCP, Python, and the web shapes editor ([SHACLC API](../API.md#shacl-compact-syntax-shaclc)). Conversion refuses inexpressible triples by name, and linting checks shapes and embedded SPARQL ([linting guide](../USAGE.md#linting)).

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

The `shacl-af` profile materializes triple rules, SPARQL rules, and `spin:rule` queries ([input graphs API](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Active shapes evaluate 2017 or `shnex:` expressions in ascending `sh:order` groups to fixpoint (default 100 rounds) or in one-pass mode. Embedded queries enforce pre-binding and refuse VALUES, MINUS, `SERVICE`, and rebinding `$this`. Each round reserves 25% of remaining memory and rolls back minted terms on failure.

Named shapes graphs track staleness automatically. SPIN rules need an outer `CONSTRUCT` and translate text queries, constructs, and templates (blank-node arguments refused). Fuseki `sh:Rules` terms map directly. Maintained runs update local rules at affected nodes; nonlocal reads, SPIN, property functions, volatile functions, or absence dependencies replay the order or trigger a full run (64 orders cached per program).

### ShEx

With the default `shex` feature, Sparkles validates ShEx 2.2 in ShExC, ShExJ, and ShExR ([ShEx API](../API.md#shex-validation)). Supported constructs include `EXTENDS`, abstract and external shapes, annotations, Test semantic actions, and inline, local, or outbound-policy HTTP imports. Shape maps evaluate focus patterns and budgeted SPARQL selectors (without `SERVICE`) using stratified greatest-fixed-point typing.

```sh
curl -X POST 'http://localhost:3030/ds/shex?graph=default' \
  -H 'Content-Type: application/json' \
  -d '{"schema":"PREFIX ex: <http://ex.org/> ex:PersonShape { ex:name . }","schemaFormat":"shexc","map":"{FOCUS a ex:Person}@ex:PersonShape"}'

sparkles shex validate --loc db --schema people.shex \
  --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
```

## Write-time validation

SHACL and ShEx write guards validate candidate commits through dataset settings ([guard management](../USAGE.md#managing-the-write-time-guard)), the [write-time API](../API.md#write-time-validation), or startup flags. Both guards can run together with independent modes and baselines.

```sh
sparkles settings validation set --loc db --mode reject --grandfather --shapes shapes.ttl
sparkles settings validation status --loc db --format json
```

```mermaid
flowchart TD
    write["Candidate Write State"] --> valid{"Config and digest valid?"}
    valid -->|"no"| failClosed["Refuse (Fail-Closed)"]
    valid -->|"yes"| local{"Localized?"}
    local -->|"yes"| inc["Incremental Check"]
    local -->|"no or shapes changed"| full["Full Validation"]
    inc --> baseline{"Grandfather?"}
    full --> baseline
    baseline -->|"yes"| added["New violations"]
    baseline -->|"no"| allResults["All violations"]
    added --> viol{"Count > 0?"}
    allResults --> viol
    viol -->|"no"| commit["Commit"]
    viol -->|"yes"| mode{"Mode"}
    mode -->|"reject"| reject["HTTP 422"]
    mode -->|"warn"| warn["Commit and warn"]
```

Grandfathering baselines existing violations so unrelated writes commit cleanly while new violations trigger `reject` (HTTP 422) or `warn`.

- **Localization:** the SHACL guard tracks recursive references across both versions. Disconnected SPARQL patterns invalidate targets only when their matched term changes; explicit `GRAPH` reads retain full checks.
- **Fail-closed safety:** unreadable schemas refuse commits, and copied ShEx schemas verify digests before install or reuse. Skipping validation on a local write flags the commit `unvalidated`.
- **Walk limits and telemetry:** the ShEx guard bounds tracked reader nodes and scanned edges, falling back to full validation when exhausted and aborting on cancel, deadline, or allocation refusal. Telemetry emits `sparkles_validation_*` metrics, logs, and stats.

Shape forms edit nested blank nodes, SHACL 1.2 lists, and alternatives atomically ([nested forms](../visualization/ontology-workbench.md#nested-forms-lists-and-alternatives)); Explore badges violations and previews dry-run fixes ([validation overlay](../USAGE.md#the-validation-overlay)).

Each guard also records the results that every validated commit introduced and resolved
([data quality history](../API.md#data-quality-history)). The
[Quality card](../USAGE.md#the-quality-card) of the dataset page draws the counts over the
commits and names the commits that introduced the current results. A backfill validates
past commits, and a search finds the introducing commit of a result older than the record.
A result found after commits that were not validated names the last commit observed without
it. Setting `record` to `false` in the configuration removes the history and keeps none.

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../images/validation-overlay.png)

### Guards from OWL axioms

An ontology can supply the shapes of a write guard. `sparkles ontology guards` and the [guards route](../API.md#ontology) compile domains, ranges, restrictions, cardinalities, functional properties and disjointness into closed-world SHACL shapes, and list the axioms that no shape enforces.

```sh
sparkles ontology guards --loc db > guards.ttl
sparkles settings validation set --loc db --mode reject --shapes guards.ttl
```

The shapes treat different IRIs as different individuals and a missing value as a violation. A cardinality of an object property counts the values that are IRIs or blank nodes, and one of a data property counts the literals. They follow the class hierarchy only through `rdfs:subClassOf` triples in the validated graphs, and they do not follow subproperties. The guard keeps the compiled shapes when the ontology changes, so they are compiled again after an edit.

## Gate suite validation

Gate suites validate candidate branch changes against pinned or inline SHACL shapes, ShEx schemas, SPARQL checks, and the OWL checks `chk:UnsatisfiableClassesCheck` and `chk:ConservativityCheck` ([gate suites API](../API.md#required-gate-suites)).

- **Linting and previews:** `chk:LintCheck` lints stored queries or shapes' embedded queries. Merge previews report blocking and advisory findings before publication.
- **Restrictions:** embedded SHACL queries read only the candidate default graph; both SHACL queries and gate ShEx refuse `SERVICE`, and gate ShEx also refuses semantic actions and fixed blank-node selectors.
- **Conservativity:** `chk:ConservativityCheck` classifies the target and the merged result and reports each subsumption, unsatisfiable class and individual type over the target's names that a merge adds or loses. It covers merge requests and vocabulary change requests, since both run the branch's suites.
- **OWL and receipts:** the OWL checks use the fail-closed OWL reader. Protected branches require pinned suites under the writer lock and finite budgets (unless overridden by admin for exact heads), recording a receipt marked stale when inputs change.

## Schema discovery and drafted shapes

Sparkles maintains exact per-graph schemas incrementally and drafts starter SHACL or ShEx shapes ([constraints API](../API.md#constraints-layer), [class profiles API](../API.md#class-profiles), [drafted shapes API](../API.md#drafted-shapes)).

- **Reports and VoID:** counts classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, max multiplicity, and subclass roots/cycles separately from declarations (`detail=subjectClasses` adds subject classes per predicate). Turtle/VoID output emits VoID.
- **Profiles and diffs:** class profiles pair classes with SHACL rules and Manchester axioms; schema diffs compare states. Cursor pagination pins one snapshot, budgets fail without truncating, and stores over 10 million quads ground Ask from statistics.
- **Drafting:** emits starter SHACL or ShEx covering cardinalities, node kinds, datatypes, classes, allowed values, languages, patterns, ranges, inverses, one-hop blank nodes, and optional closed shapes.

```sh
curl 'http://localhost:3030/$/schema/ds/shapes?format=shaclc'
sparkles schema --loc db --draft-shapes --support 0.95 --closed > shapes.ttl
```

![Explore Schema tab listing observed classes, undeclared types, and the Person property profile with Draft shapes](../images/schema.png)

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| SHACL and ShEx validation | Core complete | Write guards, SHACLC, and gates; endpoints refuse restricted callers. |
| SHACL-AF and SPIN rules | Core complete | Maintained order groups; lacks query-time reasoning, explanations, and witnesses. |
| Guards from OWL axioms | Core complete | HTTP, CLI and Rust only. Keys, irreflexive properties, `owl:hasSelf` and defined datatypes compile to no shape. |
| Schema discovery | Complete | Reports, diffs, and drafted shapes; check drafting limits before enforcing. |

- **SHACL 1.2 exclusions:** omits reifier constraints, custom functions, and property keywords `sh:uniqueValuesFor`, `sh:subsetOf`, and `sh:someValue`.
- **Additional SHACL 1.2 and ShEx 2.2 exclusions:** SHACL 1.2 also omits `sh:rootClass` and `sh:singleLine`; ShEx 2.2 omits `RESTRICTS` and `EXACTLY`.
- **Guard persistence:** only standalone ShEx guards with copied schemas restore cached typing after clean shutdown. A matching disconnected SHACL-SPARQL read can trigger a full check.
- **Drafting limits:** cross-class links require support 1, patterns need all-string properties, ranges use inline numbers/dates, and sequence paths stop at one hop (comments only in ShEx).

---
description: SHACL Core, SPARQL, 1.2, and Compact Syntax, ShEx 2.2, incremental write-time guards, OWL-derived guards, branch gates, and schema discovery.
---

# SHACL, ShEx, and write guards

Unchecked writes introduce invalid triples into queries and derived facts. Sparkles validates RDF graphs and materialized inferences in parallel with SHACL and ShEx 2.2, blocks nonconformant commits with incremental write-time guards, checks branch merges through gate suites, and drafts starter shapes from observed data.

To inspect SHACL shapes and violations in the browser, start a server and open `/ui/datasets?demo=bio-demo`, which includes a `NamedClassLabelShape` graph flagging unlabeled classes.

## Validation layers

Validation runs on demand, on every candidate commit, or at branch merge.

| Layer | Entry point | Outcome |
|---|---|---|
| Ad-hoc validation | HTTP validation routes or local CLI. | Returns a report without blocking writes. |
| Write-time commit guard | Dataset validation settings or server flag. | Rejects (HTTP 422) or warns on candidate commits. |
| Protected-branch gate | Branch gate suite configuration. | Blocks merges or publishes a signed gate receipt. |

## Ad-hoc validation

Sparkles validates asserted graphs and materialized inferences against SHACL Core, SHACL-SPARQL, SHACL 1.2 (`shnex:` node expressions, target-where filters, and list constraints), SHACL Compact Syntax (`.shaclc`), and ShEx 2.2 (ShExC, ShExJ, and ShExR).

```http
POST /{ds}/shacl?graph=default
POST /api/v1/datasets/{ds}/validation/shex?graph=default
```

Validate a running dataset with a SHACLC shape file or a ShEx schema over HTTP:

```sh
curl -X POST 'http://localhost:3030/catalog/shacl?graph=default' \
  -H 'Content-Type: text/shaclc' \
  --data-binary @shapes.shaclc

curl -X POST 'http://localhost:3030/api/v1/datasets/catalog/validation/shex?graph=default' \
  -H 'Content-Type: application/json' \
  -d '{"schema":"PREFIX ex: <http://ex.org/> ex:PersonShape { ex:name . }","schemaFormat":"shexc","map":"{FOCUS a ex:Person}@ex:PersonShape"}'
```

For local files or CI pipelines without a server, run the standalone CLI validators (both exit with status 1 on nonconformance):

```sh
sparkles graph validate shacl --input graph.ttl --shapes shapes.shaclc --format text
sparkles graph validate shex --input graph.ttl --schema people.shex \
  --shape-map '{FOCUS a ex:Person}@ex:PersonShape'
```

SHACL Advanced Features (`shacl-af`) and `spin:rule` queries also run as a materialization profile; see [Reasoning and rules](reasoning-and-rules.md). The browser shapes editor at `/ui/workbench/shapes` edits shapes visually with live commit previews.

![Workbench SHACL shapes editor displaying PersonShape and an EmployerShape sequence path with commit preview controls](../images/shape-editor.png)

## Write guards and branch gates

Write-time guards check candidate commits before publication and can run SHACL and ShEx together with independent modes and baselines.

```http
PUT  /api/v1/datasets/{ds}/settings/validation
GET  /api/v1/datasets/{ds}/settings/validation
GET  /api/v1/datasets/{ds}/validation/timeline
POST /api/v1/datasets/{ds}/validation/backfill
```

Install a rejecting SHACL guard on a running dataset with grandfathering enabled, so pre-existing violations are baselined while new violations fail with HTTP 422:

```sh
curl -X PUT http://localhost:3030/api/v1/datasets/catalog/settings/validation \
  -H 'Content-Type: application/json' \
  -d '{"mode":"reject","baseline":"grandfather","shapes":{"graphs":["urn:x-shapes:main"]}}'
```

Add `dryRun=true` on SPARQL Updates, Graph Store writes, uploads, or patches to preview guard findings before committing. Guards fail closed: an unreadable schema or invalid digest refuses writes until repaired.

### Quality timelines and Explore overlays

Every validated commit records which violations were introduced and resolved. The dataset Quality card plots violation counts over commit history and links active findings to introducing commits when known. Introducing commits may be unknown after heavy truncation, for findings predating the record, or across validation gaps. The `/api/v1/datasets/{ds}/validation/backfill` route validates older commits retroactively.

In Explore, the validation overlay badges violating nodes and lets curators preview fixes before committing.

![Explore showing SHACL violation badges, severity legend, and guarded fix preview](../images/validation-overlay.png)

### OWL-compiled guards

OWL classification evaluates domains, ranges, cardinalities, and disjointness under the open-world assumption. To enforce those axioms as closed-world commit checks, compile them into SHACL shapes via `POST /api/v1/datasets/{ds}/ontology/guards` or the local CLI:

```sh
sparkles graph ontology guards --store ./db > guards.ttl
```

The compiler reports any axioms that have no closed-world SHACL counterpart. Recompile the shapes whenever the ontology changes.

### Branch gate suites

Protected branches can require a gate suite before any merge or vocabulary change request commits.

```http
PUT /api/v1/datasets/{ds}/branches/{name}/gate
GET /api/v1/datasets/{ds}/branches/{name}/gate/runs
```

A gate suite combines pinned or inline SHACL shapes, ShEx schemas, SPARQL checks, query lint checks (`chk:LintCheck`), and two OWL checks:

- **`chk:UnsatisfiableClassesCheck`:** catches newly unsatisfiable classes.
- **`chk:ConservativityCheck`:** reports any subsumption, unsatisfiable class, or individual type over the target vocabulary that a merge adds or removes.

Merge previews evaluate the suite before publication and record a receipt marked stale if inputs move.

## Schema discovery

Sparkles tracks exact per-graph class and predicate statistics incrementally and drafts starter SHACL or ShEx shapes from observed data.

```http
GET /api/v1/datasets/{ds}/schema
GET /api/v1/datasets/{ds}/schema/profiles
GET /api/v1/datasets/{ds}/schema/shapes?format=shaclc
GET /api/v1/datasets/{ds}/schema/diff
```

Draft starter shapes from a live dataset or local store:

```sh
curl 'http://localhost:3030/api/v1/datasets/catalog/schema/shapes?format=shaclc&support=0.95'
sparkles graph schema --store ./db --draft-shapes --support 0.95 --closed > shapes.ttl
```

Drafted shapes include cardinalities, node kinds, datatypes, allowed values, language tags, string patterns, inline numeric or date ranges, and one-hop blank-node shapes. Review drafted shapes before installing them as rejecting write guards.

![Explore Schema tab listing observed classes, undeclared types, and the Person property profile with Draft shapes](../images/schema.png)

## Tradeoffs and limits

- **Caller restrictions:** ad-hoc SHACL and ShEx HTTP endpoints refuse callers with graph or triple read restrictions.
- **SHACL 1.2 and ShEx 2.2 exclusions:** SHACL 1.2 omits reifier constraints, custom functions, and five property keywords listed in [Limits and tradeoffs](../reference/limits.md); ShEx 2.2 omits `RESTRICTS` and `EXACTLY`.
- **OWL-to-guard coverage:** OWL keys, irreflexive properties, `owl:hasSelf`, and defined datatypes compile to no SHACL shape, and compiled shapes follow `rdfs:subClassOf` triples without subproperty expansion.
- **Gate query bounds:** embedded SHACL queries in gates read only the candidate default graph and refuse `SERVICE`; gate ShEx also refuses semantic actions and fixed blank-node selectors.

For exact CLI flags and HTTP payloads, see [CLI reference](../reference/cli.md) and [HTTP and protocol API](../reference/http-api.md). For browser form editing and shape authoring, see [Ontology and schema workbench](ui-ontology-workbench.md). For full specification coverage, see [Standards and compatibility](../CAPABILITIES.md) and [Limits and tradeoffs](../reference/limits.md).

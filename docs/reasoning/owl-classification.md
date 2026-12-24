---
description: OWL 2 axiom model, functional and Manchester syntax, concurrent EL, Horn-SHIQ, and bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML.
---

# OWL 2 ontologies, classification, and ROBOT

`sparkles-owl` (enabled by the default `ontology` feature) provides an OWL 2 structural axiom model, functional and Manchester syntax parsers, profile validators, a concurrent consequence-based classifier, DL Query, ROBOT-compatible CLI pipelines, and openCAESAR/OML support. See [Reasoning and validation](README.md) for rule materialization and query-time reasoning.

## OWL 2 ontologies

Sparkles maps RDF graphs to OWL 2 structural axioms, checks profile grammars and datatypes, and exposes atomic axiom edits across Rust (`ds.ontology()`), HTTP (`/$/ontology/{ds}`), CLI (`sparkles ontology`), Python, Node.js, JVM (`SparklesOnt.model` and `jena-ontapi`), and MCP ([API.md](../API.md#ontology)).

- Structural reads map default or named graphs while following caller-readable `owl:imports`, and `imports=fetch` retrieves missing imports on live ontology reads under the outbound policy. Lenient mode infers undeclared types with diagnostics, while strict mode preserves unmapped triples and rejects shared list cells.
- A lenient read infers named classes from `owl:AllDisjointClasses`, including `rdf:Statement` in imported lists. It leaves other reserved vocabulary in its original role. It warns for each n-ary axiom that remains unmapped, such as a list with no evidence for the property kind.
- Profile checks validate OWL 2 DL global restrictions alongside EL, QL, and RL grammars, datatype lexical forms, facets, XML Schema regexes, RFC 4647 language ranges, and exclusive-canonical `rdf:XMLLiteral`.
- OWL 2 Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams into triples across loaders, `LOAD`, and Graph Store writes. `POST /$/ontology/{ds}/parse`, the CLI, bindings, and MCP parse Manchester expressions and one-line axioms against dataset prefixes, local names, and labels. Axiom edits auto-declare entities, clean orphan blank nodes, and support commit diffs and [entity search](../search/README.md#entity-search).

## OWL 2 classification

`sparkles_owl::classify` (`ds.ontology().classify()`, `POST /$/ontology/{ds}/classify`, `sparkles ontology classify`, bindings, and MCP `ontology_classify`) computes named-class taxonomies, equivalences, unsatisfiable classes, and consistency across three consequence-based tiers.

| Tier | Covered constructs | Defaults and fallback |
|---|---|---|
| **OWL 2 EL** | Intersections, existentials, `owl:Thing`/`owl:Nothing`, individuals, property hierarchy, chains, transitivity, reflexivity, domains, ranges, disjointness, `ObjectHasSelf`, EL datatypes/keys, negative assertions, anonymous individuals | Always active; `--el-only`, `elOnly`, or `--reasoner ELK` restricts to EL |
| **Horn-SHIQ** | Inverses, universals, positive `≤1` maxima, simple-role object minima ≥2 beside individuals, property characteristics, dualizable complements, OWL 2 DL datatypes | Default (64× input budget, 1 GiB floor); retries with `horn_deferred` before EL fallback (`horn_over_budget`) |
| **Disjunctive Tier D** | Unions, complements, left-hand universals, self restrictions, reflexive properties, data restrictions, functionality, datatype definitions, bounded counting and rooted runs (nominals, assertions, keys) | Default under work/width bounds; falls back to Horn (`dl_over_budget`) |

The classifier activates Horn and disjunctive rules only when the input axioms require them, falling back to lower tiers and certifying exact class bounds when a higher tier hits its memory or work budget. Strict runs refuse incomplete taxonomies with HTTP 422 `classification-incomplete`, while partial runs return every proven subsumption and the set of `incomplete` classes on timeout, cancellation, or budget exhaustion. See [reasoning architecture and optimizations](optimizations.md) for the peer-directory indexing, deferred automaton states, Horn bounds, datatype bounds, and finite-model internals. Core Horn memory bounds, shared normalization prefixes, and parallel definition projection are detailed in [Horn bounds and module fallback for DL](optimizations.md#horn-bounds-and-module-fallback-for-dl).

![OWL 2 classification flow across Tier E (OWL 2 EL), Tier H (Horn-SHIQ), and Tier D (Disjunctive, Counting, Rooted), with budget-gate fallbacks into Horn bounds and datatype bounds certification producing complete or partial taxonomies](../images/owl-classification-tiers.svg)

```sh
curl -X POST http://localhost:3030/$/ontology/ds/classify \
  -H 'Content-Type: application/json' \
  -d '{"strict":true}'

sparkles ontology classify --loc db --strict --format json
sparkles ontology classify dl.ofn --timeout 10 --partial --format json
```

### Completeness, partial results, and benchmarks

Classification includes assertions by default; pass `--no-assertions` or `assertions: false` to classify terminology alone. Every response distinguishes whole-input completeness (`complete`) from completeness over accepted axioms (`completeForTaken`), and lists any excluded axioms and unmapped triples. Passing `--strict` or `strict: true` refuses incomplete runs before writing a target graph, while `--partial` or `partial: true` returns proven subsumptions, a bounded list of `incomplete` classes, and consistency (`consistent`, `inconsistent`, `unknown`) without caching or writing once saturation has begun (CLI exit status `2` applies only to otherwise clean partial answers).

Direct file commands (`sparkles ontology classify|check FILE`) parse RDF/XML, Turtle, N-Triples, N3, and `.ofn` in parallel in memory. Measured EL, Horn-SHIQ, DL, and ROBOT timings against ELK, Konclude, and ROBOT 1.9.11 are tracked in the [OWL 2 EL](../benchmarks/owl-el.md) and [OWL 2 DL](../benchmarks/owl-dl.md) benchmark reports.

### Kept reads, restart reload, and background jobs

Each dataset caches unrestricted classifications under a 1 GiB LRU across four slots (terminology-only or assertion-inclusive, combined with default or EL-only). Assertion-only commits reuse terminology, and incremental classification updates normalized axioms while reusing unaffected contexts for eligible EL, Horn, and unrooted disjunctive edits.

`GET /$/ontology/{ds}/classification` and bindings read kept parents, children, roots, equivalents, unsatisfiability, and warnings at an exact commit without triggering a new classification run (`classification=kept` in Browse and Workbench). Retained entailments also expose paged object and data property hierarchies (`part=objectRoots|objectParents|objectChildren|objectEquivalents` and `data*`) plus individual types and members (`part=types`, `part=members`) when `assertions=true`.

```sh
curl 'http://localhost:3030/$/ontology/ds/classification?assertions=true&part=roots'

curl -G http://localhost:3030/$/ontology/ds/classification \
  --data-urlencode 'assertions=true' \
  --data-urlencode 'part=parents' \
  --data-urlencode 'about=http://ex.org/Professor'
```

Persistent datasets and branches store class taxonomies, bounded property hierarchies
and direct individual types in checksummed `SPKCLSF` version 2 files. Version 1 files
restore class taxonomies alone. The [classification API](../API.md#reading-a-kept-classification)
also checks one bounded support for a named clause under its exact result pin.

Large ontologies run as durable `classify` server jobs with lease renewal, and `PUT /$/ontology/{ds}/auto` debounces post-commit classification without reclassifying its own writes ([API: Automatic classification](../API.md#automatic-classification)). Asserted and inferred hierarchies can also be compared in [Ontology workbench](../visualization/ontology-workbench.md#ontology-editor).

## DL Query and ROBOT commands

The [ontology review API](../API.md#ontology-review-and-refactoring) formats whole Manchester documents, checks axiom supports and compares classified hierarchies across commits and branches. An operator-installed sandbox can run an external DL adapter.

DL Query can retain one private RL base per eligible shared ontology and assertion mode. This trades up to 256 MiB of estimated retained memory per mapping for reuse at one commit. The query definition rolls back after each read.

- `ds.ontology().dl_query()`, `POST /$/ontology/{ds}/dl-query`, `sparkles ontology dl-query`, bindings, and MCP `ontology_dl_query` answer Manchester, functional, and JSON class expressions with equivalents, direct or inferred superclasses and subclasses, and instances. OWL 2 EL expressions saturate incrementally against kept taxonomies, while non-EL expressions fall back to demand OWL 2 RL over an in-memory copy unless `elOnly` is set.
- `sparkles ontology reason`, `reduce`, `relax`, and `materialize` mirror ROBOT 1.9.11 flags, exit codes, and in-process chaining over `--input` files, `--loc` stores or `--server` datasets, writing `.ofn`, `.owx`, `.omn`, `.obo`, `.json`, `.owl`, `.ttl`, or `.nt` (optionally gzipped). `--reasoner ELK` runs EL rules alone, while `--reasoner hermit` or `jfact` enables strict completeness by default.
- `/ui/workbench/ontology` combines asserted and inferred trees, Manchester frames, DL Query, diff previews, and session branches ([Ontology workbench](../visualization/ontology-workbench.md#ontology-editor)).

A chain reads a server dataset with `--server URL --dataset NAME` on its first
command. It pages the structural axioms with assertions, checking the dataset,
branch, commit, import targets and storage generation on every page.
Compaction can reorder assertions, so a generation change stops the chain
before write-back. Retry the chain from the start. The first JSON page reports
unmapped triples, including assertions, so strict mode rejects the same
incomplete input as a local read. The chain runs locally and `--output` writes
local files. The first command can also specify `--write-back`. After every step
succeeds, Sparkles sends the final added and removed axioms to the ontology
edit endpoint in one request with the original `If-Match` validator. An unchanged
result sends no edit. A stale head, changed import map, header replacement
or oversized edit prevents publication. If the server reports a missing
removal or a different removal count, the command fails after the edit.
Inspect the dataset before retrying.

```sh
sparkles ontology reason --server http://localhost:3030 --dataset vocab --write-back relax reduce --output release.ofn
```

```sh
curl -X POST http://localhost:3030/$/ontology/ds/dl-query \
  -H 'Content-Type: application/json' \
  -d '{"expression":"Person and (teaches some Course)","answers":["directSuperclasses","subclasses","instances"]}'

sparkles ontology dl-query "partOf some Cell" --loc db
```

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

```sh
sparkles ontology reason --input go.owl \
  materialize --term BFO:0000050 \
  reduce --output y.owl
```

## OML and openCAESAR models

Sparkles loads openCAESAR OWL 2 exports from files or named graphs while following `owl:imports`. On openCAESAR's Kepler16b sample, the classifier matches Openllet's taxonomy and individual types (excluding SWRL rule variables) and detects bundle inconsistencies across disjointness, keys, functional properties, universals, and OWL 2 DL datatypes. `sparkles serve --fuseki-config` runs openCAESAR `.fuseki.ttl` files directly to serve `owl-load`, `owl-query`, and `owl-shacl` against `owl-reason` graphs.

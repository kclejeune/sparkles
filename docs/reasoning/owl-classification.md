---
description: OWL 2 axiom model, functional and Manchester syntax, concurrent EL, Horn-SHIQ, and bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML.
---

# OWL 2 ontologies, classification, and ROBOT

Sparkles includes `sparkles-owl` (enabled by the default `ontology` feature) for working with OWL 2 ontologies without an external JVM reasoner. It provides a structural axiom model, functional and Manchester syntax parsers, profile validators, a concurrent consequence-based classifier, DL Query, ROBOT-compatible CLI pipelines, and openCAESAR/OML support. For rule materialization and query-time reasoning, see [Reasoning and validation](README.md).

## OWL 2 ontologies

Sparkles maps RDF graphs to OWL 2 structural axioms, checks profile grammars and datatypes, and supports atomic axiom edits across Rust, HTTP, CLI, Python, Node.js, JVM, and MCP ([ontology API](../API.md#ontology)).

- **Structural reads and imports:** reads map default or named graphs while following caller-readable `owl:imports`, and live reads can fetch missing imports under the outbound policy. Lenient mode infers undeclared types with diagnostics; strict mode preserves unmapped triples and rejects shared list cells. Lenient reads also infer named classes from `owl:AllDisjointClasses` (including `rdf:Statement` in imported lists), leave other reserved vocabulary in its original role, and warn for each unmapped n-ary axiom.
- **Profile and datatype validation:** checks validate OWL 2 DL global restrictions alongside EL, QL, and RL grammars, datatype lexical forms, facets, XML Schema regexes, RFC 4647 language ranges, and exclusive-canonical `rdf:XMLLiteral`.
- **Syntaxes and atomic edits:** OWL 2 Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams into triples across loaders, `LOAD`, and Graph Store writes. The HTTP API, CLI, bindings, and MCP parse Manchester expressions and one-line axioms against dataset prefixes, local names, and labels. Axiom edits auto-declare entities, clean orphan blank nodes, and support commit diffs and [entity search](../search/README.md#entity-search).

## OWL 2 classification

Classification computes named-class taxonomies, equivalences, unsatisfiable classes, and consistency across three consequence-based tiers, available from Rust, HTTP, CLI, language bindings, and MCP `ontology_classify`.

| Tier | Covered constructs | Defaults and fallback |
|---|---|---|
| OWL 2 EL | Intersections, existentials, top/bottom classes, individuals, property hierarchies, chains, transitivity, reflexivity, domains, ranges, disjointness, self restrictions, EL datatypes/keys, negative assertions, anonymous individuals. | Always active. Can be restricted to EL alone via CLI, HTTP, or `ELK` selection. |
| Horn-SHIQ | Inverses, universals, positive cardinality-1 maxima, simple-role object minima of 2 or more beside individuals, property characteristics, dualizable complements, OWL 2 DL datatypes. | Default (64x input budget, 1 GiB floor). Retries deferred mode before EL fallback (`horn_over_budget`). |
| Disjunctive Tier D | Unions, complements, left-hand universals, self restrictions, reflexive properties, data restrictions, functionality, datatype definitions, bounded counting, and rooted runs (nominals, assertions, keys). | Default under work and width bounds. Falls back to Horn (`dl_over_budget`). |

Horn and disjunctive rules activate only when the input axioms require them. When a higher tier hits its memory or work budget, the classifier falls back to lower tiers and certifies exact class bounds. Strict runs refuse incomplete taxonomies with HTTP 422 `classification-incomplete`. Partial runs return proven subsumptions and the set of `incomplete` classes on timeout, cancellation, or budget exhaustion. See [reasoning architecture and optimizations](optimizations.md) for peer-directory indexing, deferred automaton states, datatype bounds, and finite-model internals, and [Horn bounds and module fallback for DL](optimizations.md#horn-bounds-and-module-fallback-for-dl) for core Horn memory bounds and projection details.

![OWL 2 classification flow across Tier E (OWL 2 EL), Tier H (Horn-SHIQ), and Tier D (Disjunctive, Counting, Rooted), with budget-gate fallbacks into Horn bounds and datatype bounds certification producing complete or partial taxonomies](../images/owl-classification-tiers.svg)

```sh
curl -X POST http://localhost:3030/$/ontology/ds/classify \
  -H 'Content-Type: application/json' \
  -d '{"strict":true}'

sparkles ontology classify --loc db --strict --format json
sparkles ontology classify dl.ofn --timeout 10 --partial --format json
```

### Completeness, partial results, and benchmarks

Classification includes assertions by default; terminology-only mode excludes them. Every response separates whole-input completeness (`complete`) from completeness over accepted axioms (`completeForTaken`) and lists excluded axioms and unmapped triples. Strict mode refuses incomplete runs before writing a target graph. Partial mode returns proven subsumptions, a bounded list of `incomplete` classes, and consistency (consistent, inconsistent, or unknown) without caching or writing once saturation begins. Clean partial answers exit with CLI status 2.

Direct file commands parse RDF/XML, Turtle, N-Triples, N3, and Functional-Style Syntax in parallel in memory. Measured EL, Horn-SHIQ, DL, and ROBOT timings against ELK, Konclude, and ROBOT 1.9.11 appear in the [OWL 2 EL](../benchmarks/owl-el.md) and [OWL 2 DL](../benchmarks/owl-dl.md) benchmark reports.

### Kept reads, restart reload, and background jobs

Each dataset caches unrestricted classifications in a 1 GiB LRU across four slots: terminology-only or assertion-inclusive, combined with default or EL-only. Assertion-only commits reuse terminology, and incremental classification updates normalized axioms while reusing unaffected contexts for eligible EL, Horn, and unrooted disjunctive edits.

Kept-classification reads return parents, children, roots, equivalents, unsatisfiability, and warnings at an exact commit without running the classifier again. Browse and Workbench request the same view through kept-classification mode. Retained entailments also expose paged object and data property hierarchies, plus individual types and members when assertions are included.

```sh
curl 'http://localhost:3030/$/ontology/ds/classification?assertions=true&part=roots'

curl -G http://localhost:3030/$/ontology/ds/classification \
  --data-urlencode 'assertions=true' \
  --data-urlencode 'part=parents' \
  --data-urlencode 'about=http://ex.org/Professor'
```

Persistent datasets and branches store class taxonomies, bounded property hierarchies, and direct individual types in checksummed `SPKCLSF` version 2 files; version 1 files restore class taxonomies alone. The [kept-classification API](../API.md#reading-a-kept-classification) also checks one bounded support for one named clause per read under an exact result pin.

Large ontologies run as durable `classify` server jobs with lease renewal. Automatic classification debounces post-commit runs without reclassifying its own writes ([automatic classification API](../API.md#automatic-classification)). Asserted and inferred hierarchies can be compared side by side in the [Ontology workbench](../visualization/ontology-workbench.md#ontology-editor).

![Ontology workbench showing the asserted tree beside the kept inferred hierarchy with Professor under Teacher](../images/ontology-inferred.png)

## DL Query and ROBOT commands

The [ontology review API](../API.md#ontology-review-and-refactoring) formats whole Manchester documents, checks axiom supports, and compares classified hierarchies across commits and branches. An operator-installed sandbox can run an external DL adapter.

DL Query can retain one private RL base per eligible shared ontology and assertion mode. That cache trades up to 256 MiB of estimated retained memory per mapping for reuse at one commit, and the query definition rolls back after each read.

- **DL Query:** Rust, HTTP, CLI, bindings, and MCP `ontology_dl_query` evaluate Manchester, functional, and JSON class expressions, returning equivalents, direct or inferred superclasses and subclasses, and instances. OWL 2 EL expressions saturate incrementally against kept taxonomies. Non-EL expressions fall back to demand OWL 2 RL over an in-memory copy unless restricted to EL alone.
- **ROBOT-compatible pipelines:** the reason, reduce, relax, and materialize subcommands mirror ROBOT 1.9.11 flags, exit codes, and in-process chaining over local files, stores, or server datasets. Outputs write Functional-Style Syntax, OWL/XML, Manchester, OBO, JSON, RDF/XML, Turtle, or N-Triples (optionally gzipped). Selecting `ELK` runs EL rules alone; selecting `hermit` or `jfact` enables strict completeness by default.
- **Ontology workbench:** `/ui/workbench/ontology` combines asserted and inferred trees, Manchester frames, DL Query, diff previews, and session branches ([Ontology workbench](../visualization/ontology-workbench.md#ontology-editor)).

Chained commands can read a server dataset by supplying the server and dataset on the first step. The chain pages structural axioms with assertions while verifying the dataset, branch, commit, import targets, and storage generation on every page. Compaction can reorder assertions, so a generation change stops the chain before write-back; retry from the start. The first JSON page reports unmapped triples, including assertions, so strict mode rejects the same incomplete input as a local read.

Steps execute locally and write local output files. With write-back enabled, Sparkles sends the final added and removed axioms to the ontology edit endpoint in one conditional request carrying the original `If-Match` validator. An unchanged result sends no edit. A stale head, changed import map, header replacement, or oversized edit prevents publication. If the server reports a missing removal or a different removal count, the command fails after the edit; inspect the dataset before retrying.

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

Sparkles loads openCAESAR OWL 2 exports from files or named graphs while following `owl:imports`. On openCAESAR's Kepler16b sample, the classifier matches Openllet's taxonomy and individual types (excluding SWRL rule variables) and detects bundle inconsistencies across disjointness, keys, functional properties, universals, and OWL 2 DL datatypes. Running the server with a Fuseki config accepts openCAESAR `.fuseki.ttl` files directly to serve ontology loading, querying, and SHACL validation against reasoning graphs.

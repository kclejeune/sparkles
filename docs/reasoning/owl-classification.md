---
description: OWL 2 axiom model, functional and Manchester syntax, concurrent EL, Horn-SHIQ, and bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML.
---

# OWL 2 ontologies, classification, and ROBOT

Sparkles ships `sparkles-owl` (default `ontology` feature) to read, validate, edit, classify, and query OWL 2 ontologies without an external JVM reasoner. For rule materialization and query rewriting, see [Reasoning and validation](README.md).

## Interactive preview

Start a local server (source builds need the optional UI build) and open [http://localhost:3030/ui/datasets?demo=bio-demo](http://localhost:3030/ui/datasets?demo=bio-demo):

```sh
sparkles serve
```

The **Biomedical ontology** preset loads a heart-disorder ontology and SHACL shape graph with three starter queries and an **Open the ontology editor** link on `Myocarditis` to compare stated and inferred hierarchies.

## OWL 2 ontologies

Sparkles maps RDF graphs to OWL 2 structural axioms, validates grammars and datatypes, and executes atomic edits across Rust, HTTP, CLI, bindings, and MCP ([ontology API](../API.md#ontology)).

- **Reads and imports:** reads default or named graphs with caller-readable `owl:imports`; live reads can fetch missing imports under the outbound policy. Strict mode preserves unmapped triples and rejects shared list cells. Lenient mode infers undeclared types (including named classes from `owl:AllDisjointClasses` and `rdf:Statement` members of imported lists) and warns on unmapped n-ary axioms.
- **Validation:** checks OWL 2 DL global restrictions, EL/QL/RL grammars, datatype lexical forms, facets, XML Schema regexes, RFC 4647 ranges, and exclusive-canonical `rdf:XMLLiteral`.
- **Syntaxes and edits:** Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams through loaders, `LOAD`, and Graph Store. Manchester expressions and one-line axioms parse against prefixes, local names, and labels. Edits auto-declare entities, remove orphan blank nodes, and feed commit diffs and [entity search](../search/README.md#entity-search).

## OWL 2 classification

Three consequence-based tiers compute named-class taxonomies, equivalences, unsatisfiable classes, and consistency across Rust, HTTP, CLI, bindings, and MCP `ontology_classify`. Higher tiers run only when input axioms need them.

```mermaid
flowchart TD
    input["Axioms and optional assertions"] --> need{"Rules the axioms need"}
    need -->|"EL only"| el["Tier E: OWL 2 EL"]
    need -->|"Horn-SHIQ"| hrun["Tier H: Horn-SHIQ"]
    need -->|"Disjunctive"| drun["Tier D: Disjunctive, Counting, Rooted"]
    drun -->|"dl_over_budget"| hrun
    hrun -->|"horn_over_budget"| el
    el --> done{"Result complete?"}
    hrun --> done
    drun --> done
    done -->|"no, strict"| err["HTTP 422 classification-incomplete"]
    done -->|"no, partial"| part["Proven subsumptions and incomplete set"]
    done -->|"no, default"| excl["Result with excluded axioms listed"]
    done -->|"yes"| kept["Kept SPKCLSF v2 taxonomy"]
```

| Tier | Covered constructs | Default budget and fallback |
|---|---|---|
| OWL 2 EL | Intersections, existentials, top/bottom classes, individuals, property hierarchies, chains, transitivity, reflexivity, domains, ranges, disjointness, self restrictions, EL datatypes/keys, negative assertions, anonymous individuals. | Always active; selectable alone via CLI, HTTP, or `ELK`. |
| Horn-SHIQ | Inverses, universals, positive cardinality-1 maxima, simple-role object minima of 2 or more beside individuals, property characteristics, dualizable complements, OWL 2 DL datatypes. | 64x input budget (1 GiB floor); deferred retry, then EL (`horn_over_budget`). |
| Disjunctive Tier D | Unions, complements, left-hand universals, self restrictions, reflexive properties, data restrictions, functionality, datatype definitions, bounded counting, rooted runs. | Bounded work and width; falls back to Horn (`dl_over_budget`). |

See [optimizations](optimizations.md) and [Horn bounds and module fallback](optimizations.md#horn-bounds-and-module-fallback-for-dl) for automata, deferred states, and datatype bounds.

```sh
curl -X POST http://localhost:3030/$/ontology/ds/classify \
  -H 'Content-Type: application/json' \
  -d '{"strict":true}'

sparkles ontology classify dl.ofn --timeout 10 --partial --format json
```

### Completeness, partial results, and benchmarks

Classification includes assertions by default. Responses separate whole-input completeness (`complete`) from accepted-axiom completeness (`completeForTaken`), listing excluded axioms and unmapped triples. Strict mode refuses incomplete runs before writing; partial mode returns proven subsumptions and a bounded `incomplete` set without caching (CLI exit 2).

File commands parse RDF/XML, Turtle, N-Triples, N3, and `.ofn` in parallel in memory. Benchmarks against ELK, Konclude, and ROBOT 1.9.11 live in [OWL 2 EL](../benchmarks/owl-el.md) and [OWL 2 DL](../benchmarks/owl-dl.md).

### Kept reads, restart reload, and background jobs

Each dataset caches unrestricted runs in a 1 GiB LRU across four slots (terminology-only or with assertions, default or EL-only). Assertion-only commits reuse terminology, and eligible EL, Horn, and unrooted disjunctive edits reuse unaffected contexts.

Kept-classification reads return hierarchies, equivalents, unsatisfiability, warnings, and paged property and individual views at an exact commit without reclassifying. Persistent stores save checksummed `SPKCLSF` v2 files (v1 restores classes alone), and the [kept-classification API](../API.md#reading-a-kept-classification) checks one bounded support for one named clause per read.

```sh
curl -G http://localhost:3030/$/ontology/ds/classification \
  --data-urlencode 'assertions=true' \
  --data-urlencode 'part=parents' \
  --data-urlencode 'about=http://ex.org/Professor'
```

Large ontologies run as durable `classify` jobs with lease renewal and `--classify-memory-mb` budgets; auto-classification debounces post-commit runs ([API](../API.md#automatic-classification)). The [Ontology workbench](../visualization/ontology-workbench.md#ontology-editor) pairs asserted and inferred trees.

![Ontology workbench showing the asserted tree beside the kept inferred hierarchy with Professor under Teacher](../images/ontology-inferred.png)

## DL Query and ROBOT commands

The [ontology review API](../API.md#ontology-review-and-refactoring) formats Manchester documents, checks supports, and diffs hierarchies across commits and branches. Sandboxed external DL adapters are supported.

- **DL Query:** evaluates Manchester, functional, and JSON expressions via Rust, HTTP, CLI, bindings, and MCP `ontology_dl_query`. EL saturates incrementally against kept taxonomies; non-EL falls back to demand OWL 2 RL on an in-memory copy (optional 256 MiB private RL base cache per mapping, rolled back per read).
- **Locality modules:** `sparkles ontology module` and the [module route](../API.md#ontology) extract the `bot`, `top` or `star` module of a set of entities, which preserves every OWL 2 DL entailment over them. `--evaluate` measures how many entailments over the seed each module, a neighborhood and another retrieval slice keep.
- **ROBOT-compatible pipelines:** `reason`, `reduce`, `relax`, and `materialize` mirror ROBOT 1.9.11 flags, exit codes, and in-process chaining across RDF/OWL formats (optionally gzipped). Selecting ELK runs EL alone; HermiT or JFact enables strict completeness by default.
- **Server chaining and write-back:** supplying `--server` and `--dataset` pages axioms with assertions while verifying dataset, branch, commit, imports, and storage generation on every page. Write-back sends one conditional `If-Match` edit when axioms change; stale heads, changed imports, header replacements, compaction, or oversized edits prevent publication. If the server reports a missing removal or a different removal count, the command fails after the edit has applied; inspect the dataset before retrying.

```sh
sparkles ontology reason --server http://localhost:3030 --dataset vocab --write-back relax reduce --output release.ofn
sparkles ontology dl-query "partOf some Cell" --loc db
```

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

## OML and openCAESAR models

Sparkles loads openCAESAR OWL 2 exports with `owl:imports` and serves `.fuseki.ttl` files directly. On Kepler16b, classification matches Openllet's taxonomy and individual types (excluding SWRL rule variables) and catches disjointness, key, functional, universal, and DL datatype inconsistencies.

## Status and limits

| Area | Status | Current boundaries |
|---|---|---|
| OWL 2 ontology API and edits | Core complete | Live reads fetch imports with write access; historical and pinned reads cannot fetch. |
| OWL 2 classification | Partial | Bounded DL runs may omit axioms; verify `complete` even when `completeForTaken` is true. |
| Locality modules | Core complete | HTTP, CLI and Rust only. Ask and GraphRAG do not ground on modules (item 1731). |
| Kept reads and durable jobs | Core complete | `SPKCLSF` v2 reload and durable jobs; verify result commit after new edits. |

- **Rebuilds:** rooted edits and changes to keys, data properties, datatypes, anonymous individuals, or role ranges trigger full reclassification. Non-EL DL Queries copy the ontology in memory.
- **Syntax and parsing:** omits textual OML syntax. Classification reads cardinalities under the open world, and [guards from OWL axioms](validation.md#guards-from-owl-axioms) check them against the data. Large RDF lists can exceed read row limits, and Jena `@prefix` IRIs require angle brackets.
- **ROBOT and datatypes:** ROBOT omits `--prevent-invalid-references true`, and ill-typed literal support is incomplete. Datatype bounds fail when axioms distinguish undefined datatypes, valueless literals, or regex patterns while still charging budget.

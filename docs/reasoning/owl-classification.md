---
description: OWL 2 axiom model, functional and Manchester syntax, concurrent EL, Horn-SHIQ, and bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML.
---

# OWL 2 ontologies, classification, and ROBOT

`sparkles-owl` (cargo feature `ontology`, on by default) implements the OWL 2 structural axiom model, RDF mappings, functional-style and Manchester syntax parsers, profile validators, a concurrent consequence-based classifier, DL Query, ROBOT-compatible CLI pipelines, and openCAESAR/OML interoperability. Return to [Reasoning and validation](README.md) for rule-based materialization and query-time reasoning.

## OWL 2 ontologies

| Capability | Behavior and surfaces |
|---|---|
| Structural reads and multisets | Maps triples from default or named graphs following caller-readable `owl:imports`. With `imports=fetch`, the server summary and check reads first fetch missing imports into graphs through the outbound policy. Lenient reads infer undeclared types with diagnostics; strict reads keep unmapped triples and reject shared list cells. Disjointness and `DifferentIndividuals` axioms preserve repeated operands in sorted multisets. |
| Profile and literal checks | Validates OWL 2 DL global restrictions and EL, QL, and RL grammars alongside datatype lexical forms, facets, XML Schema regexes, RFC 4647 language ranges, and `rdf:XMLLiteral` content in exclusive canonical form, which the RDF/XML reader writes for `rdf:parseType="Literal"`. `sparkles_owl::profiles::partition` splits axioms for `owl-rl` diagnostics and `owl-ql` rewriting. |
| APIs, edits, diffs, and syntaxes | Rust `ds.ontology()`, HTTP `/$/ontology/{ds}`, CLI `sparkles ontology`, Python, Node.js, JVM (`SparklesOnt.model` / `jena-ontapi`), and MCP expose summaries, entity listings, atomic axiom edits (auto-declaring entities and cleaning orphan blank nodes), commit diffs, and [entity search](../search/README.md#entity-search). |

OWL 2 Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams into triples across loaders, `LOAD`, and Graph Store writes. The W3C OWL 2 suite runs via `mise run test:owl` (`crates/sparkles-owl/tests/w3c_owl_known.txt` tracks five data differences). `sparkles_owl::manchester` (`POST /$/ontology/{ds}/parse`, CLI, bindings, MCP) parses Manchester expressions and one-line axioms against prefixes, local names, and labels ([API.md](../API.md#ontology), [F21](../specs/F21-ontology-api.md)).

![Ontology editor with the class tree and Manchester-syntax frame of Professor](../images/ontology-editor.png)

## OWL 2 classification

`sparkles_owl::classify` (`ds.ontology().classify()`, `POST /$/ontology/{ds}/classify`, `sparkles ontology classify`, bindings, and MCP `ontology_classify`) computes named-class taxonomies, equivalences, unsatisfiable classes, and consistency across three tiers ([F24](../specs/F24-owl-classification/SPEC.md#outcome)).

| Tier | Covered constructs | Defaults and fallback |
|---|---|---|
| **OWL 2 EL** | Intersections, existentials, `owl:Thing`/`owl:Nothing`, individuals, property hierarchy, chains, transitivity, reflexivity, domains, ranges, disjointness, `ObjectHasSelf`, EL datatypes and keys, negative assertions, and anonymous individuals. | Always active. `--el-only`, `elOnly`, or `--reasoner ELK` restricts runs to EL alone. |
| **Horn-SHIQ** | Inverses, universals, positive `≤1` maxima, simple-role object minima of two or more beside individuals, property characteristics, dualizable complements, and OWL 2 DL datatypes. | Active by default (64× input budget, 1 GiB floor). Overflow retries with deferred automaton states (`horn_deferred`) before falling back to EL (`horn_over_budget`). |
| **Disjunctive Tier D** | Unions, complements, left-hand universals, self restrictions, reflexive properties, data restrictions, functionality, datatype definitions, plus bounded counting and rooted runs for nominals, assertions, and keys. | Active by default under bounded work and width limits. Overflow falls back to Horn (`dl_over_budget`; roadmap [item 1011](../ROADMAP.md)). |

Tier D checks large datatype components as their premises meet at one subject. Conflicts preserve premise conditions, and a cover can supply several alternative data values.

Tier D keeps an inclusion with two classes on its left, such as `A ⊓ B ⊑ C ⊔ D`, under both classes, so it fires on whichever of the two a context derives last. A class that eight or more such inclusions share also gets a directory of them by their other class. A context or individual that derives the shared class then visits only the inclusions whose other class it already holds. The directory changes which inclusions a derivation step visits and never what the run derives. It takes 12 bytes for each inclusion it lists and a fixed header, which count against the classification's memory limit. The directory is optional. When the memory limit or the caller's pool refuses it, the run keeps the plain lists, and a run that kept the directory and then stopped on memory starts again without it before a lower tier takes over. The entries that a lookup in the directory reads count toward Tier D's work bound, as one derived conclusion for every 16 entries.

An inclusion of the form `⊤ ⊑ ∀r.¬A ⊔ H`, where `A` is a named class and `H` is a union of named classes, is read as `∃r.A ⊑ H`. It then fires where an `r` edge reaches an `A` and no longer adds a universal restriction to every context. A run that counts successors keeps the first reading, since its cardinality rules use the universal restriction. A run over an ontology with individuals or nominals keeps the first reading too, since its rules for individuals can pass their work bound on the second reading where they finish on the first.

Horn and disjunctive rules activate only when the ontology requires them. When Horn saturation exceeds its memory budget, the classifier retries with eligible unfolded automaton states deferred and sets `Stats::horn_deferred` when the retry completes within budget ([F24 deferred states](../specs/F24-owl-classification/SPEC.md#deferred-states-of-the-horn-rules)). Any tier that still exceeds its budget falls back to the tier below and records overflow and omitted axioms in its coverage report.

A complete Horn run can also classify certain ontologies with finite enumerations
and union domains or ranges. The classifier checks that the reduced ontology
preserves named-class and instance answers, then reports coverage against the
original axioms. The [F24 projection rules](../specs/F24-owl-classification/SPEC.md#item-1706-model-projection-and-universal-propagation)
describe which occurrences allow this reduction.

For nonrecursive unions of named classes combined with positive qualified
counts of two, the classifier can certify a Horn taxonomy using countermodels.
A bottom-locality module checks any remaining disputed subsumptions. The
certificate shares the run’s memory allowance, deadline and cancellation
callback. An inconclusive certificate returns control to ordinary classification.

When a bounded run of Tier D falls back and leaves axioms out, the classifier
tries to settle the ontology from Horn ontologies that bound it. A lower bound
weakens each axiom that is not Horn, and up to four upper bounds strengthen it
by choosing one disjunct, so a class or individual whose answers agree in both
has its exact answer. The lower bound also takes lemmas, such as the class
above the disjuncts that a disjointness leaves an element. When named
individuals take different disjuncts of one axiom, or are the distinct members
of an enumeration, guarded upper bounds apply a choice only to the elements
that are not known to satisfy the axiom already, and a further round gives each
kind of element choices of its own. Tier D then classifies the bottom-locality
module of the classes left open, when that module names no individual. The answer is complete
and reports `bounds_certified`, and the bounds share the run's memory limit,
deadline and cancellation. The [F24 bounds](../specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback)
give the rewriting and the cases that decline.

An axiom with a literal of a datatype outside the OWL 2 datatype map, with a datatype
that has no definition or with a `pattern` facet is outside the datatype checker. The
classifier bounds such an ontology from below and above by two ontologies that the
checker reads, and their equal answers are the ontology's complete answer, which
reports `shape_certified`. A datatype without a definition is read as a set of values
that no axiom fixes, and a literal of a datatype outside the map as some value. An
ontology whose bounds differ keeps the answer of its own run, with those axioms left
out. The [F24 bounds](../specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker)
give the rewriting and the cases that decline.

For repeated named individuals, the DL classifier can share one type row among
subjects with identical class assertions and identical role assertions to fixed
individuals. Realization and class descriptions still list each original name.
Enumerations, equality, differences and negative assertions fix the names they
mention. Edits cause the classifier to check the original assertions again.

For counted ontologies with enumerated classes or ranges, the classifier can
check a finite countermodel against the original axioms. Positive answers
require a forward derivation or a resolution proof valid over arbitrary
domains. Classification publishes the checked result once every class pair and
named type is decided. The [F24 finite-model rules](../specs/F24-owl-classification/SPEC.md#checked-finite-models-for-counted-frontiers)
describe the work allowance and fallback.

A complete rooted run without counting normally has an allowance of at least
524,288 conclusions, or 32 per visible named class when larger. With a memory
limit and the deterministic driver, it can use one conclusion per 256 configured
bytes, up to 4,194,304, when that increases the allowance. Root-derivation and
clause-queue guards bound the extension. An explicit `Limits::dl_work` takes
precedence. Every allocation still needs memory admission.

![OWL 2 classification flow across Tier E (OWL 2 EL), Tier H (Horn-SHIQ), and Tier D (Disjunctive, Counting, Rooted), with budget-gate fallbacks into Horn bounds and datatype bounds certification producing complete or partial taxonomies](../images/owl-classification-tiers.svg)

### Completeness, partial results, and benchmarks

Classification reads assertions alongside terminology by default. `complete` holds when the taxonomy is complete for the whole input, whereas `completeForTaken` reports completeness for accepted axioms. `--strict` or `strict: true` refuses incomplete runs with HTTP 422 `classification-incomplete`. Passing `--partial` or `partial: true` (CLI exit 2) returns proven subsumptions, `incomplete` class lists, and consistency (`consistent`, `inconsistent`, or `unknown`) on deadline, cancellation, or budget stop without caching or writing to a graph.

For example, the [GO comparison](../benchmarks/el-classification/RESULTS.md#whelk-and-konclude)
found that Konclude inferred seven more direct edges and fourteen more subsumptions
from an inverse property axiom outside EL. Check `completeForTaken` alongside the
excluded axioms before treating the result as complete for the input.

* On `forge`, [eight-thread EL classification](../benchmarks/el-classification/RESULTS.md#against-elk)
  took 77 ms for GO and 393 ms for ChEBI lite. ELK took 579 ms and 2,591 ms.
* On `atlas`, [47 ORE Horn files](../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude)
  gave geometric mean speedups over Konclude of 11.5× at one thread and 12.0× at four.
* In the [Phase 8 reference comparison](../benchmarks/el-classification/RESULTS.md#ore-2015-dl-held-out-and-final-set-item-603-phase-8),
  build `d8c62b212` completed 249 of 384 inputs, 132 were partial, one timed out and two failed to parse.
  Konclude agreed on all 249 and HermiT on all 236 it completed. The
  [later coverage sweep](../benchmarks/el-classification/RESULTS.md#horn-bounds-on-the-ore-2015-dl-held-out-and-final-set)
  at `7da47f53c` completed 345 inputs, with 38 partial and one timeout.

Direct file commands (`sparkles ontology classify|check FILE`) parse RDF/XML, Turtle, N-Triples, N3, and `.ofn` in parallel in memory.

### Kept reads, restart reload, and background jobs

Datasets cache the latest unrestricted classification across four slots (terminology-only vs. assertion-inclusive, default vs. EL-only) under a 1 GiB LRU cap (~74 MB for GO). Eligible EL, Horn, and unrooted disjunctive edits patch normalized axioms and reuse unaffected contexts incrementally, while assertion-only commits reuse cached terminologies. A kept EL run also patches the last taxonomy, and a classifier that covers each run as it ends keeps and patches the coverage of a run that leaves axioms out (raising its retained estimate for an EL-only GO run from about 122 MB to 209 MB; dataset slots cover after the run and keep no retained coverage; [F24](../specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification)). `GET /$/ontology/{ds}/classification` and kept-classification bindings return bounded parents, equivalents, unsatisfiability, and warnings pinned to exact commits without re-running classification, feeding Browse and Workbench frames via `classification=kept`. Each kept result also pages its object and data property hierarchies (`part=objectRoots`, `objectParents`, `objectChildren`, `objectEquivalents` and their `data` forms) and, with `assertions=true`, the direct named types of individuals and the members of a class (`part=types`, `part=members`). These entailments cost retained memory in proportion to the properties, individuals and types, and a restart reload keeps the class taxonomy alone ([F24](../specs/F24-owl-classification/SPEC.md#kept-property-and-individual-entailments-item-1380)).

Persistent datasets and branches save kept slots in checksummed `SPKCLSF` v1 files for on-demand restart reload. Large ontologies such as SNOMED CT run as durable `classify` server jobs with lease renewal, and `PUT /$/ontology/{ds}/auto` debounces automatic classification after commits without reclassifying its own taxonomy writes ([API: Automatic classification](../API.md#automatic-classification)).

![Ontology editor showing asserted and classifier-inferred class trees side by side](../images/ontology-inferred.png)

## DL Query and ROBOT commands

| Surface | Capabilities |
|---|---|
| DL Query | `ds.ontology().dl_query()`, `POST /$/ontology/{ds}/dl-query`, bindings, `sparkles ontology dl-query`, and MCP `ontology_dl_query` return equivalents, direct/inferred superclasses or subclasses, and instances for Manchester, functional-style, and JSON expressions. |
| ROBOT commands | `sparkles ontology reason`, `reduce`, `relax`, and `materialize` mirror ROBOT 1.9.11 flags, exit codes, and single-process chaining over `--input` files or `--loc` databases, writing `.ofn`, `.owx`, `.omn`, `.obo`, `.json`, `.owl`, `.ttl`, or `.nt` (optionally gzipped). |
| Workbench editor | `/ui/workbench/ontology` pairs asserted and inferred trees with Manchester frames, DL Query, previews, and session branches ([Ontology workbench](../visualization/ontology-workbench.md#ontology-editor)). |

OWL 2 EL DL Query expressions saturate incrementally against the matching kept taxonomy; expressions outside EL fall back to demand OWL 2 RL over an in-memory copy unless `elOnly` is set. With `--reasoner ELK`, ROBOT outputs match ROBOT 1.9.11 axiom for axiom on GO and ChEBI lite ([ROBOT comparison](../benchmarks/el-classification/RESULTS.md#robot)), and `--reasoner hermit|jfact` enables strict completeness by default.

```sh
sparkles ontology reason --input go.owl \
  materialize --term BFO:000050 \
  reduce --output y.owl
```

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

## OML and openCAESAR models

Sparkles reads openCAESAR OWL 2 exports from files or named graphs while following `owl:imports`. On openCAESAR's Kepler16b sample, the classifier matches Openllet's taxonomy and individual types (excluding SWRL rule variables) and detects bundle inconsistencies across disjointness, keys, functional properties, universals, and OWL 2 DL datatypes ([F24](../specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models)). `sparkles serve --fuseki-config` runs openCAESAR `.fuseki.ttl` configurations directly to serve `owl-load`, `owl-query`, and `owl-shacl` against `owl-reason` graphs.

## Known gaps

| Area | Current limitation | Roadmap |
|---|---|---|
| Reads and ROBOT | Only the summary and check reads fetch missing `owl:imports`, and reads lack a dedicated size budget and full cold-read cancellation. Ill-typed literal semantics remain open, and ROBOT commands lack `--server` and `--prevent-invalid-references true`. | [Items 539, 559, 663, 685, 687](../ROADMAP.md) |
| Classification coverage | Bounded rooted and counting runs can fall back to Horn (partial inputs remain on the 384-file ORE 2015 DL sweep). Horn bounds decline when a module or full ontology falls outside the SROIQ(D) tableau's fragment or bounds, or exceeds the memory ceiling before closing. Rooted edits and edits touching keys, data properties, datatypes, anonymous individuals, or role ranges rebuild in full; the editor frames do not read kept property and individual entailments, a restart reload drops them, and explanation links and typed Python/Node kept selectors remain open. | [Items 603, 954, 955, 1011, 1220, 1339, 1365, 1380, 1381, 1670, 1745, 1746](../ROADMAP.md) |
| OML and SWRL | OWL 2 DL classification evaluates DL-safe SWRL rules parsed from functional-style syntax, RDF/XML, Turtle, OWL/XML and JSON, while materialization, query-time reasoning, and dataset-store SWRL routing remain open. Lenient reads skip `owl:AllDisjointClasses` with undeclared members, large `all-disjoint-classes` lists hit row limits, closed-world cardinality checks and OML textual syntax are absent, and Jena rule `@prefix` IRIs require angle brackets. | [Items 971, 973–977, 1020, 1302](../ROADMAP.md) |
| Datatypes outside the checker | The bounds for undefined datatypes, literals without a value and patterns decline when an axiom tells two such values or patterns apart, and an ontology whose bounds decline pays for their runs. A pattern has no automaton, and an edit of a kept ontology with such a construct classifies from nothing. | [Item 1750](../ROADMAP.md) |

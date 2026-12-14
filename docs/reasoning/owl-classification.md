---
description: OWL 2 axiom model, functional and Manchester syntax, concurrent EL, Horn-SHIQ, and bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML.
---

# OWL 2 ontologies, classification, and ROBOT

`sparkles-owl` (default `ontology` feature) provides the OWL 2 axiom model, RDF mappings, functional and Manchester parsers, profile validators, a concurrent consequence-based classifier, DL Query, ROBOT CLI pipelines, and openCAESAR/OML support. See [Reasoning and validation](README.md) for rule materialization and query-time reasoning.

## OWL 2 ontologies

Sparkles maps RDF graphs to OWL 2 structural axioms, validates profile grammars and datatypes, and exposes atomic edits across Rust, HTTP, CLI, bindings, and MCP.

- Structural reads map default or named graphs following caller-readable `owl:imports`, and `imports=fetch` fetches missing imports on server summary and check reads through the outbound policy. Lenient reads infer undeclared types with diagnostics, strict reads preserve unmapped triples and reject shared list cells, and disjointness and `DifferentIndividuals` keep repeated operands in sorted multisets.
- Profile and literal checks validate OWL 2 DL global restrictions and EL, QL, and RL grammars alongside datatype lexical forms, facets, XML Schema regexes, RFC 4647 language ranges, and exclusive-canonical `rdf:XMLLiteral` (written by RDF/XML for `rdf:parseType="Literal"`). `sparkles_owl::profiles::partition` splits axioms for `owl-rl` diagnostics and `owl-ql` rewriting.
- Rust `ds.ontology()`, HTTP `/$/ontology/{ds}`, CLI `sparkles ontology`, Python, Node.js, JVM (`SparklesOnt.model` and `jena-ontapi`), and MCP expose summaries, entity listings, atomic axiom edits (auto-declaring entities and cleaning orphan blank nodes), commit diffs, and [entity search](../search/README.md#entity-search).

OWL 2 Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams into triples across loaders, `LOAD`, and Graph Store writes. The W3C OWL 2 suite has [five known data differences](../../crates/sparkles-owl/tests/w3c_owl_known.txt). `sparkles_owl::manchester` (`POST /$/ontology/{ds}/parse`, CLI, bindings, MCP) parses Manchester expressions and one-line axioms against prefixes, local names, and labels ([API.md](../API.md#ontology), [ontology API design](../specs/F21-ontology-api.md)).

## OWL 2 classification

`sparkles_owl::classify` (`ds.ontology().classify()`, `POST /$/ontology/{ds}/classify`, `sparkles ontology classify`, bindings, MCP `ontology_classify`) computes named-class taxonomies, equivalences, unsatisfiable classes, and consistency across three consequence-based tiers ([classification design](../specs/F24-owl-classification/SPEC.md#outcome)).

| Tier | Covered constructs | Defaults and fallback |
|---|---|---|
| **OWL 2 EL** | Intersections, existentials, `owl:Thing`/`owl:Nothing`, individuals, property hierarchy, chains, transitivity, reflexivity, domains, ranges, disjointness, `ObjectHasSelf`, EL datatypes/keys, negative assertions, anonymous individuals | Always active; `--el-only`, `elOnly`, or `--reasoner ELK` restricts to EL |
| **Horn-SHIQ** | Inverses, universals, positive `≤1` maxima, simple-role object minima ≥2 beside individuals, property characteristics, dualizable complements, OWL 2 DL datatypes | Default (64× input budget, 1 GiB floor); retries with `horn_deferred` before EL fallback (`horn_over_budget`) |
| **Disjunctive Tier D** | Unions, complements, left-hand universals, self restrictions, reflexive properties, data restrictions, functionality, datatype definitions, bounded counting and rooted runs (nominals, assertions, keys) | Default under work/width bounds; falls back to Horn (`dl_over_budget`) |

Horn and disjunctive rules activate only when required. On Horn memory overflow, the classifier retries with deferred automaton states (`Stats::horn_deferred`; [deferred states](../specs/F24-owl-classification/SPEC.md#deferred-states-of-the-horn-rules)) before falling back to EL and recording omitted axioms in coverage.

- Tier D checks large datatype components where premises meet at one subject, preserving conflict conditions and multi-value covers. Binary left-hand inclusions (`A ⊓ B ⊑ C ⊔ D`) index under both classes, classes shared by 8+ inclusions build an optional peer directory (12 bytes per entry plus header, charged to memory, dropped on memory retry, with 16 lookup entries counting as 1 Tier D work unit), and inclusions `⊤ ⊑ ∀r.¬A ⊔ H` rewrite to `∃r.A ⊑ H` unless counting, individuals, or nominals are present.
- Horn runs classify eligible finite enumerations and union domains or ranges when the reduction preserves named-class and instance answers ([projection rules](../specs/F24-owl-classification/SPEC.md#item-1706-model-projection-and-universal-propagation)). Nonrecursive named-class unions with positive qualified counts of 2 certify Horn taxonomies via countermodels and bottom-locality modules within the run's memory, deadline, and cancellation limits.
- After a Tier D fallback, Horn bounds (`bounds_certified`) weaken non-Horn axioms for a lower bound and build up to four upper bounds (plus disjointness lemmas and guarded per-kind choices for distinct individuals and enumerations). Classes agreeing across bounds are exact, while open classes without named individuals run through a bottom-locality module in Tier D ([Horn bounds](../specs/F24-owl-classification/SPEC.md#horn-bounds-after-a-fallback)).
- Datatype bounds (`shape_certified`) bound axioms containing non-OWL-2 datatypes, undefined datatypes, or `pattern` facets from below and above using checker-readable ontologies, certifying completeness when both bounds agree ([datatype bounds](../specs/F24-owl-classification/SPEC.md#bounds-for-constructs-outside-the-datatype-checker)).
- Identical named-individual assertions share one type row (fixed by enumerations, equality, differences, and negative assertions, and rechecked on edit). Counted ontologies with enumerations check finite countermodels while requiring forward derivations or resolution proofs for positive answers ([finite-model rules](../specs/F24-owl-classification/SPEC.md#checked-finite-models-for-counted-frontiers)). Rooted non-counting runs allow at least 524,288 conclusions (or 32 per visible named class), scaling under a deterministic memory limit at 1 conclusion per 256 bytes up to 4,194,304 unless overridden by `Limits::dl_work`.

![OWL 2 classification flow across Tier E (OWL 2 EL), Tier H (Horn-SHIQ), and Tier D (Disjunctive, Counting, Rooted), with budget-gate fallbacks into Horn bounds and datatype bounds certification producing complete or partial taxonomies](../images/owl-classification-tiers.svg)

### Completeness, partial results, and benchmarks

Classification includes assertions by default. `complete` indicates completeness for the whole input; `completeForTaken` covers accepted axioms. `--strict` / `strict: true` rejects incomplete runs with HTTP 422 `classification-incomplete`. `--partial` / `partial: true` (CLI exit 2) returns proven subsumptions, `incomplete` classes, and consistency (`consistent`, `inconsistent`, `unknown`) on deadline, cancellation, or budget stop without caching or writing. Direct file commands (`sparkles ontology classify|check FILE`) parse RDF/XML, Turtle, N-Triples, N3, and `.ofn` in parallel in memory.

In the [GO comparison](../benchmarks/el-classification/RESULTS.md#whelk-and-konclude), Konclude inferred 7 more direct edges and 14 more subsumptions from an inverse property outside EL; always inspect `completeForTaken` alongside excluded axioms.

- On `forge`, [8-thread EL classification](../benchmarks/el-classification/RESULTS.md#against-elk) took 77 ms for GO and 393 ms for ChEBI lite (ELK: 579 ms and 2,591 ms).
- On `atlas`, [47 ORE Horn files](../benchmarks/el-classification/RESULTS.md#the-horn-rules-with-individuals-against-konclude) ran 11.5× faster than Konclude on 1 thread and 12.0× on 4 threads (geometric mean).
- In [coverage checks](../benchmarks/el-classification/RESULTS.md#classification-coverage), MONDO completed twice with 47 unsatisfiable classes; two ORE inputs returned partial taxonomies with exit 0.

### Kept reads, restart reload, and background jobs

Each dataset caches unrestricted classifications under a 1 GiB LRU across 4 slots (terminology-only vs. assertion-inclusive × default vs. EL-only; GO uses ~74 MB). Assertion-only commits reuse terminology. [Incremental classification](../specs/F24-owl-classification/SPEC.md#incremental-native-dl-classification) updates normalized axioms and reuses unaffected contexts for eligible EL, Horn, and unrooted disjunctive edits (retaining coverage raises EL-only GO from ~122 MB to 209 MB; dataset slots recompute coverage after each run).

`GET /$/ontology/{ds}/classification` and bindings serve parents, equivalents, unsatisfiability, and warnings at an exact commit (`classification=kept` in Browse/Workbench). [Retained entailments](../specs/F24-owl-classification/SPEC.md#kept-property-and-individual-entailments-item-1380) add paged property hierarchies (`part=objectRoots|objectParents|objectChildren|objectEquivalents` and `data*`) plus `part=types` and `part=members` when `assertions=true`; restarts restore only the class taxonomy.

Persistent datasets and branches persist kept slots in checksummed `SPKCLSF` v1 files for on-demand reload. Large ontologies (such as SNOMED CT) run as durable `classify` server jobs with lease renewal, and `PUT /$/ontology/{ds}/auto` debounces post-commit classification without reclassifying its own writes ([API: Automatic classification](../API.md#automatic-classification)). [Compare asserted and inferred hierarchies in Diff](../visualization/ontology-workbench.md#ontology-editor).

## DL Query and ROBOT commands

Sparkles pairs interactive Manchester DL Query evaluation with single-process ROBOT-compatible release pipelines.

- `ds.ontology().dl_query()`, `POST /$/ontology/{ds}/dl-query`, bindings, `sparkles ontology dl-query`, and MCP `ontology_dl_query` evaluate DL Queries and return equivalents, direct or inferred superclasses and subclasses, and instances for Manchester, functional, and JSON expressions. EL expressions saturate incrementally against kept taxonomies, while non-EL expressions fall back to demand OWL 2 RL on an in-memory copy unless `elOnly` is set.
- `sparkles ontology reason`, `reduce`, `relax`, and `materialize` mirror ROBOT 1.9.11 flags, exit codes, and chaining over `--input` files or `--loc` stores, writing `.ofn`, `.owx`, `.omn`, `.obo`, `.json`, `.owl`, `.ttl`, or `.nt` (optionally gzipped). `--reasoner ELK` matches ROBOT 1.9.11 axiom-for-axiom on GO and ChEBI lite ([ROBOT comparison](../benchmarks/el-classification/RESULTS.md#robot)), and `--reasoner hermit` or `jfact` enables strict completeness by default.
- `/ui/workbench/ontology` combines asserted and inferred trees, Manchester frames, DL Query, previews, and session branches ([Ontology workbench](../visualization/ontology-workbench.md#ontology-editor)).

```sh
sparkles ontology reason --input go.owl \
  materialize --term BFO:0000050 \
  reduce --output y.owl
```

![DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

## OML and openCAESAR models

Sparkles loads openCAESAR OWL 2 exports from files or named graphs while following `owl:imports`. On openCAESAR's Kepler16b sample, the classifier matches Openllet's taxonomy and individual types (excluding SWRL rule variables) and detects bundle inconsistencies across disjointness, keys, functional properties, universals, and OWL 2 DL datatypes ([openCAESAR compatibility](../specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models)). `sparkles serve --fuseki-config` runs openCAESAR `.fuseki.ttl` files directly to serve `owl-load`, `owl-query`, and `owl-shacl` against `owl-reason` graphs.

## Known gaps

- Only summary and check ontology reads fetch missing `owl:imports`, and reads lack a separate size budget and may delay cancellation on cold caches.
- ROBOT commands omit `--server` and `--prevent-invalid-references true`, and ill-typed literal support is incomplete.
- Rooted and counting runs can fall back to Horn, and Horn bounds cannot certify modules outside SROIQ(D) tableau limits. Rooted edits and changes to keys, data properties, datatypes, anonymous individuals, or role ranges force full rebuilds.
- Editor frames omit retained property and individual entailments and explanation links, and Python and Node.js lack typed kept-result selectors.
- DL classification reads DL-safe SWRL from `.ofn`, RDF/XML, Turtle, OWL/XML, and JSON, while materialization, query-time reasoning, and dataset routing omit SWRL. Lenient reads skip `owl:AllDisjointClasses` with undeclared members, and large lists can exceed row limits.
- Sparkles lacks textual OML syntax and closed-world cardinality checks (enclose Jena `@prefix` IRIs in angle brackets). Datatype bounds fail when axioms distinguish undefined datatypes, valueless literals, or regex patterns; failed checks still charge budget, patterns lack automata, and edits force full reclassification.

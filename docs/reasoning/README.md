---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time RDFS and OWL 2 QL rewriting, demand derivation, and derivation explanations.
---

# Reasoning and validation

Sparkles derives inferred facts through incremental RDFS, OWL 2 RL, Jena, Datalog, and SHACL or SPIN rules alongside query-time RDFS rewriting, OWL 2 QL rewriting, and demand derivation. It also ships an OWL 2 axiom model and concurrent classifier, SHACL 1.2 and ShEx 2.2 validators with incremental write guards, schema discovery, and openCAESAR/OML support ([capability matrix](../CAPABILITIES.md#capability-status)).

| Guide | Scope |
|---|---|
| This page | Incremental RDFS, OWL 2 RL, Jena, and Datalog materialization, RDFS on read, OWL 2 QL rewriting, demand derivation, explanations, and entailment diffs. |
| [OWL 2 ontologies, classification, and ROBOT](owl-classification.md) | OWL 2 axiom API, functional and Manchester syntax, native EL / Horn-SHIQ / bounded DL classification, kept reads, DL Query, ROBOT commands, and openCAESAR/OML. |
| [SHACL, ShEx, write guards, and schema discovery](validation.md) | SHACL Core/SPARQL/1.2, SHACLC, SHACL-AF and SPIN rules, ShEx 2.2, incremental write guards, gate suites, and drafted shapes. |

```mermaid
flowchart TD
    asserted["Asserted RDF Graph"] --> rdfs["RDFS-on-Read Rewriting"]
    asserted --> demand["Demand Derivation and OWL 2 QL Rewriting"]
    asserted --> mat["Incremental RDFS, OWL 2 RL, Jena, Datalog, and SHACL-AF Materialization"]
    asserted --> owl["OWL 2 EL, Horn-SHIQ, and Disjunctive DL Classification"]
    rdfs --> answers["SPARQL Answers and Explanations"]
    demand --> answers
    mat --> answers
    owl --> tax["Kept Taxonomy, DL Queries, and ROBOT Outputs"]
```

## Reasoning, validation and schema

Inferences can be materialized incrementally or derived on demand at query time. OWL 2 classification and shape validation are documented in [OWL 2 classification](owl-classification.md) and [Validation and schema](validation.md).

### Reasoning

#### Materialization and incremental maintenance

| Area | Behavior and scale |
|---|---|
| Profiles and scale | `sparkles-reasoner`, `/$/reason`, and `sparkles infer run` materialize RDFS, OWL 2 RL, and Jena rules directly from compressed indexes. On 16 cores, LUBM(1000) RDFS (138M triples) runs in 91 s at 15.2 GiB RSS, and OWL2Bench 5-university OWL 2 RL runs in 44 s at 9.5 GiB RSS ([F16](../specs/F16-materialization-at-scale.md#outcome), [results](../benchmarks/reasoning/RESULTS.md#owl2bench)). |
| OWL 2 RL parity | `owl-rl` covers OWL 2 Profiles §4.3 tables, passes 94 of 102 verdicts across all 70 approved W3C OWL 2 RL cases in both closure and explicit-rule modes (4 known gaps, 4 unchecked), and matches Nemo triple for triple across LUBM, OWL2Bench, and checked W3C cases ([reference comparison](../benchmarks/reasoning/README.md#the-owl-2-rl-reference)). `dt-type2`, `dt-eq`, and `dt-diff` run over canonical OWL 2 data values in rules and diagnostics; `eq-ref` stays omitted, chains cover lengths 2–3, and keys cover 1–2 properties ([F23](../specs/F23-reasoner-core/SPEC.md#outcome)). |
| Closures and storage | Transitive relations, subclass/subproperty hierarchies, and `owl:sameAs` use SCC-condensation and union-find closures stored in a columnar tier (~52 bytes/fact). Default-on Union-Find canonical `owl:sameAs` compression holds equivalence cliques in O(k) memory during fixpoint evaluation. |
| Concurrency and updates | Runs in parallel (`--reason-threads`), enforces derived-triple and memory limits (50M default), updates incrementally while retaining only derived facts, and refreshes automatically via `--auto-reason` or `PUT /$/reason/{ds}/auto`. |
| Imports and diagnostics | Follows `owl:imports` via Jena location maps with crash-safe provenance journals ([API.md](../API.md#input-graphs-and-imports)), reports staleness in `/$/reason/{ds}` and `Sparkles-Inferences`, and runs 19 inconsistency checks at `/$/reason/{ds}/diagnostics`. |

Rule bodies of three or more atoms use sampled planning when cheaper than static statistics ([results](../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning)). Non-monotonic rules, blank-node creation, derived lists, multi-graph list edits, changed input graphs, or large deletions fall back to full materialization.

#### Query-time reasoning and Datalog rules

| Mode or feature | Behavior and selection |
|---|---|
| RDFS on read | Enabled via `/$/rdfs/{ds}`, `serve --rdfs`, or `query --rdfs`, matching Fuseki `--rdfs` and Jena `ja:DatasetRDFS` across 55 fixture queries ([API.md](../API.md#rdfs-on-read)). |
| Demand derivation | `reasoning=demand` derives needed facts at query time for RDFS, OWL 2 RL, or Jena rules (including backward rules) without materializing, emitting `Derive` plan nodes ([API.md](../API.md#query-time-reasoning), [F17](../specs/F17-query-time-reasoning.md#outcome)). |
| Automatic (`auto`) | `reasoning=auto` reads fresh materialization or falls back to demand derivation. Fuseki `jr:ruleMode` maps to `auto`, `demand`, or materialized ([G08](../specs/G08-fuseki-configuration.md#rule-modes-and-query-time-reasoning)). |
| OWL 2 QL rewriting | `owl-ql` rewrites queries with PerfectRef against OWL 2 QL axioms (including reflexive properties, `owl:Thing` left-hand inclusions, and datatype existentials) over named input graphs, falling back to a QL demand program past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). |
| Hybrid rules | `@hybrid jena .` splits nested backward rules for query-time evaluation ([F17 §5.2](../specs/F17-query-time-reasoning.md#52-hybrid-rules)). |

Select modes via HTTP `reasoning`, CLI `--reasoning`, MCP, Rust `ReasoningMode`, or the web UI query **Options** menu. Reasoning reserves memory from the server query pool, and demand tables cache across unrelated commits within `--derived-table-cache-mb` (default 256 MiB, 64 MiB under `--memory-profile small`, `0` disables).

![Query page Options menu with Demand RDFS reasoning and a 322-derived-facts badge](../images/query-reasoning.png)

Rule files support declared Datalog relations (`.decl`), stratified `not` negation, `head :- body.` clauses, and wildcards ([C24 §6.2](../specs/C24-json-query-languages.md#62-syntax)). Relations stay internal and work across materialization, demand derivation, and explanations; negation-free programs maintain incrementally.

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, and justifications

| Diagnostic | Behavior and interfaces |
|---|---|
<<<<<<< ours
| Why and why-not | `POST /$/reason/{ds}/explain` (plus CLI, Rust, MCP, bindings, and UI Explore) returns derivation trees across materialized, RDFS-on-read, and demand modes ([API.md](../API.md#explanations), [F18](../specs/F18-explanations-and-entailment-diffs.md#outcome)). `mode: "whyNot"` lists blocked rules and missing-fact hypotheses. |
| Entailment diffs and justifications | Compares commits or branches under one rule program (including write and merge previews; [API.md](../API.md#entailment-diffs)) and computes minimal justifications for inconsistencies and unsatisfiable classes ([API.md](../API.md#minimal-justifications)). |
| Opt-in witnesses | `ReasonOptions::witnesses` maintains bounded minimal input-quad witnesses in memory. Witnesses stay off by default because bound 8 adds ~10× runtime for RDFS and ~40× for OWL 2 RL on LUBM(10) ([results](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)). |
=======
| Why and why-not explanations | `POST /$/reason/{ds}/explain` (plus CLI, Rust, MCP, Python, Node.js, and UI Explore) returns well-founded derivation trees with bindings and builtins across materialized, RDFS-on-read, and demand modes ([API.md](../API.md#explanations), [F18](../specs/F18-explanations-and-entailment-diffs.md#outcome)). `mode: "whyNot"` lists blocked rules, verified missing-fact hypotheses, `complete` status, and inconsistency checks. |
| Entailment diffs and justifications | Compares commits or branches under one rule program with complete counts, samples, and new findings, including inside JSON write and merge previews ([API.md](../API.md#entailment-diffs)). Minimal justifications return asserted schema and data support sets for inconsistencies and unsatisfiable classes with UI branch-preview removal ([API.md](../API.md#minimal-justifications)). |
| Opt-in reasoner witnesses | `ReasonOptions::witnesses` retains bounded minimal input-quad witness sets per derived fact in memory (`Cache::witnesses`, `Cache::witness_dependents`), maintained incrementally across updates and deletions ([F18](../specs/F18-explanations-and-entailment-diffs.md#reasoner-witnesses-item-416)). |

In Rust, `diff_admitted` and `diff_preview_admitted` retain pool credit with the returned diff, whereas the original methods return an application-owned `EntailmentDiff`. Reasoner witnesses remain off by default because at a bound of 8 on LUBM(10), materialization takes ~10× longer for RDFS (574 MiB) and ~40× longer for OWL 2 RL (1.75 GiB; [results](../benchmarks/reasoning/RESULTS.md#reasoner-witnesses)).

![Resource explorer with the Why panel explaining Alice's inferred Person type via rdfs9 from Manager and Employee subclass rules and highlighting every premise on the graph](../images/explore-why.png)

### SHACL rules

The `shacl-af` profile materializes SHACL Advanced Features (`sh:TripleRule` and `sh:SPARQLRule`, passing TopBraid's rule tests) and `spin:rule` queries ([API.md](../API.md#input-graphs-and-imports)).

```sh
sparkles infer run --loc ./data/org --profile 'shacl-af?shapes=urn:x:shapes&mode=one-pass'
```

Rules evaluate over shape target nodes passing all `sh:condition` shapes (ignoring deactivated shapes and rules), supporting 2017 node expressions (`sh:this`, constants, `sh:path`/`sh:nodes`, `sh:filterShape`, `sh:intersection`, `sh:union`, `sh:SPARQLFunction`) and SHACL 1.2 `shnex:` expressions. Rules execute grouped by ascending shape and rule `sh:order` to a fixed point (`max-rounds`, default 100, aborting cleanly if exceeded) or once per group with `mode=one-pass` (matching TopBraid). Template blank nodes are deterministic per rule and solution, while `BNODE()` creates fresh nodes per call and round. Queries enforce SHACL-SPARQL pre-binding rules (refusing `VALUES`, `MINUS`, `SERVICE`, and `AS $this`), reserve one quarter of remaining run memory per round, and roll back newly minted vocabulary terms on failure before commit.

Named shapes graphs passed on the profile string are tracked for staleness, and each derived fact uses ~450 bytes in the rule-read view alongside derived storage. `spin:rule` queries require an outer `CONSTRUCT` query and translate from `sp:text`, SPIN RDF syntax (`sp:Construct` with `sp:Select` subqueries, graph patterns, property paths, expressions, built-ins, aggregates, and modifiers under shared work, depth, list, and output-size bounds), and SPIN template calls (`spin:Template` and `spin:ConstructTemplate` with `spin:body`, `spl:Argument` defaults, optional arguments, value-type checks, and `rdfs:subClassOf` inheritance; blank-node arguments are refused because templates expand to SPARQL query text), predeclaring RDF, RDFS, OWL, XSD, SHACL, and SPIN prefixes with `?this` bound per class instance. Fuseki configurations with `ja:reasonerURL sh:Rules`, `sh:shapesGraph`, and `tosh:maxIterations` map directly to `shacl-af`.

### SHACL

`sparkles-shacl` validates SHACL Core, SHACL-SPARQL, and SHACL 1.2 in parallel over the indexes, covering data and materialized inferences through Fuseki's `/{ds}/shacl` (`graph=default|union|<iri>`) and `sparkles shacl validate` (returning Turtle, N-Triples, RDF/XML, JSON-LD, JSON, or text).

SHACL 1.2 support covers `sh:targetWhere`, list constraints (`sh:memberShape`, `sh:minListLength`, `sh:maxListLength`, `sh:uniqueMembers` with `sh:detail`), and `shnex:` node expressions in targets, parameters, `sh:deactivated`, `sh:values`, `sh:defaultValue`, and constraints. SHACL Compact Syntax (`text/shaclc`) works across `/{ds}/shacl`, write guards, CLI, MCP (`validate_shacl`, `draft_shapes`), Python, and the UI shapes editor, and `sparkles shacl parse` converts between SHACLC and RDF while refusing inexpressible triples by name ([API.md](../API.md#shacl-compact-syntax-shaclc)).

`sparkles lint`, `POST /$/lint`, MCP `lint`, and the shapes editor lint Turtle, TriG, JSON-LD, and SHACLC shapes, checking embedded SPARQL in `sh:select`, `sh:ask`, `sh:construct`, and `sh:update` with `sh:declare` prefixes and pre-bound SHACL variables ([USAGE.md](../USAGE.md#linting)).

### ShEx

`sparkles-shex` validates ShEx 2.2 (cargo feature `shex`, enabled by default) across ShExC, ShExJ, and ShExR (in any supported RDF syntax), supporting `EXTENDS`, `ABSTRACT`, `EXTERNAL`, annotations, Test semantic actions, and inline, `--load-dir`, or outbound-policy HTTP imports ([API.md](../API.md#shex-validation)). Compact and JSON shape maps support `{FOCUS p o}` and budgeted `SPARQL` selectors (without `SERVICE`), using stratified greatest-fixed-point typing for recursion and negation. Validation is exposed via `POST /{ds}/shex` (JSON, ShapeMap JSON, compact, or text) and `sparkles shex validate|parse` with Jena-compatible flags.

The dataset Validate panel runs SHACL and ShEx schemas with shape maps directly in the browser beside OWL 2 RL consistency checks and nonconformant node details.

![The dataset Validate panel running a ShEx schema and shape map against the default graph with nonconformant node details beside OWL 2 RL consistency checks](../images/validate.png)

### OWL 2 ontologies

`sparkles-owl` (cargo feature `ontology`, on by default in the server) implements the OWL 2 structural axiom model, RDF forward and reverse mappings, functional-style and Manchester syntax readers, profile validators, an incremental multi-threaded classifier, DL queries, and ROBOT-compatible CLI pipelines.

#### Axiom model, syntax, profiles, and editing

| Capability | Behavior and surfaces |
|---|---|
| Structural reads and functional syntax | Maps triples from the default graph or named graphs following caller-readable `owl:imports`. Lenient reads (default) infer undeclared entity types with diagnostics, while strict reads keep unmapped triples and reject shared list cells; unmapped triples are always counted and reported. |
| Repeated disjointness and inequality operands | `DisjointClasses`, `DisjointUnion`, `DisjointObjectProperties`, `DisjointDataProperties`, and `DifferentIndividuals` store operands in a sorted `Multiset<T>` so repeated operands retain their logical meaning while equality and serialization remain order-independent. |
| Profile and literal checks | Tests OWL 2 DL global restrictions and EL, QL, and RL grammars citing recommendation rules, verifying datatype lexical forms, facets, XML Schema regexes, RFC 4647 language ranges, and balanced XML literal QNames and namespaces (full XML canonical value semantics remain roadmap [item 663](../ROADMAP.md)). |
| Accessors, edits, diffs, and Manchester syntax | Rust `ds.ontology()`, HTTP `/$/ontology/{ds}`, CLI `sparkles ontology`, Python `Dataset.ontology`, Node.js `dataset.ontology`, JVM `DatasetGraphSparkles.ontology()` / `SparklesOnt.model` (`jena-ontapi`), and MCP expose summaries, entity listings and streaming reports, atomic axiom edits, profile checks, `remove_entity`, commit diffs (`GET /$/ontology/{ds}/diff`), and [entity search](../search/README.md#entity-search). |

OWL 2 Functional-Style Syntax (`.ofn`, `text/owl-functional`) streams into triples across `sparkles load`, `sparkles ontology check FILE`, library and binding loaders, SPARQL `LOAD`, Graph Store writes, and uploads (predeclaring `owl:`, `rdf:`, `rdfs:`, and `xsd:`, and decoding `rdf:PlainLiteral`). The functional-style reader accepts repeated operands in class unions and intersections; each expression requires at least two written operands and reduces to its sole distinct operand when all are equal. The W3C OWL 2 suite runs via `mise run test:owl` (`crates/sparkles-owl/tests/w3c_owl_known.txt` tracks five known data differences).

Equivalences, unions, intersections, `SameIndividual`, and `HasKey` continue to deduplicate with `BTreeSet<T>`. Rust callers constructing the five `Multiset<T>` `AxiomKind` variants directly from a `BTreeSet<T>` convert with `.into()`, `Ontology::disjoint_unions` returns `Vec<Multiset<ClassExpression>>`, and `Axiom::disjoint_classes` keeps its generic `IntoIterator` signature. During classification, repeated class or property operands force the repeated expression or property empty and repeated individuals make `DifferentIndividuals` inconsistent, subject to each tier's role, counting, and datatype rules. `sparkles_owl::profiles::partition` splits axioms by profile grammar, powering `owl-rl` materialization warnings (referencing `crates/sparkles-reasoner/rules/owl-rl.gaps`) and OWL 2 QL rewriting.

Rust `ds.ontology()` caches the last four reads up to 2M triples each for unrestricted callers, and atomic axiom edits add automatic declarations and clean up orphan blank nodes. MCP exposes `ontology_axioms`, `ontology_entities`, `ontology_entity`, `ontology_classify`, `ontology_dl_query`, and `ontology_parse`, resolving server import targets identically to HTTP while local `--loc` CLI reads resolve dataset graphs without a server import map. Reads with `inferences` (and `--inferences` on CLI read commands) include materialized closures and report staleness across all surfaces. `sparkles_owl::manchester` (`POST /$/ontology/{ds}/parse`, bindings, `sparkles ontology parse`, and MCP `ontology_parse`) parses Manchester expressions and one-line axioms against prefixes, local names, and labels.

![The ontology editor with the class tree and the Manchester-syntax frame of Professor](../images/ontology-editor.png)

#### OWL 2 classification

`sparkles_owl::classify` (`ds.ontology().classify()`, `POST /$/ontology/{ds}/classify`, `sparkles ontology classify`, bindings, and MCP `ontology_classify`) computes named-class taxonomies, equivalences, unsatisfiable classes, and consistency using a consequence-based calculus across three tiers.

| Tier | Covered constructs | Defaults and fallback behavior |
|---|---|---|
| **OWL 2 EL** | Intersections, existentials, `owl:Thing`/`owl:Nothing`, individuals, property hierarchy, chains, transitivity, reflexivity, domains, ranges, disjointness, `ObjectHasSelf`, EL datatypes and keys, negative assertions, and anonymous individuals. | Always active. `--el-only`, `elOnly`, `el_only`, or `--reasoner ELK` restricts runs to EL alone to match ELK. Two-link EL chains ending in `owl:topObjectProperty` derive named domains up to 4,096 rows on the default path and stay unchanged in EL-only mode. |
| **Horn-SHIQ** | Inverses, universal restrictions, positive `≤1` maxima, `2 ≤ n ≤ 64` simple-role object minima beside individuals, property characteristics, dualizable complements, and OWL 2 DL datatypes via a datatype checker. | Active by default, budgeted at 64× index and axioms with a 1 GiB floor. Unresolved finite data covers report partial, and overflow falls back to EL with `Stats::horn_over_budget`. |
| **Disjunctive Tier D** | Unions, complements, left-hand object universals, self restrictions, reflexive properties, supported data restrictions, domains, ranges, functionality, datatype definitions, disjoint data properties and left universal, maximum and exact data restrictions in rooted and unrooted data attempts. | Active by default up to 384 conclusions/class (min 2,097,152, `dl_attempt_work`) and single-thread width 1,048,576 (`dl_attempt_width`) with minimized property-chain automata. Overflow falls back to Horn (`dl_over_budget`, `dl_attempt_over`; roadmap [item 1011](../ROADMAP.md)). |

The classifier runs OWL 2 EL rules for every input and adds Horn and disjunctive rules only when the input requires them. A tier exceeding its budget falls back to the tier below and records the overflow in its statistics.

```mermaid
flowchart TD
    input["Ontology and assertions"] --> el["OWL 2 EL rules · always on"]
    el --> needsHorn{"Horn constructs present?"}
    needsHorn -->|"no, or EL-only"| result["Taxonomy and consistency"]
    needsHorn -->|"yes"| horn["Horn-SHIQ rules · budgeted"]
    horn -->|"over budget"| elFallback["EL result · horn_over_budget"]
    horn --> needsD{"Disjunctive constructs present?"}
    needsD -->|"no"| result
    needsD -->|"yes"| tierD["Tier D attempt · bounded work"]
    tierD -->|"over budget"| hornFallback["Horn result · dl_over_budget"]
    tierD --> result
    elFallback --> report["Coverage and completeness report"]
    hornFallback --> report
    result --> report
```

Tier D can retain supported axioms when the original ontology contains a standalone named-class inclusion whose sole superclass restriction is an existential over one ordinary named data property with a single `xsd:pattern` facet on `xsd:string`, reporting the omitted inclusion and evaluating coverage over the original ontology.

| Classifier mechanism | Behavior and bounds |
|---|---|
| Universal inference on successor edges | Indexes expressions capable of yielding a universal consequence (covering automaton transitions and negative existential consequences) and skips non-matching clause holders before sorting. |
| Counting and rooted classification | Activates counting only for cardinality and object-property axioms (work bound 262,144). Rooted runs handle nominals, individuals, assertions, object keys, and `owl:topObjectProperty` with Nom depth up to 4 ([F24 outcome](../specs/F24-owl-classification/SPEC.md#outcome)). |
| Rooted clause selection | Selects all maximal literals in linear time for local-variable, successor-term, and function-free ground heads under the shared ground order, preserving order and ties. Equality or mixed heads use pairwise order. |
| Self restrictions | Disjunctive and rooted runs handle `ObjectHasSelf` and `ReflexiveObjectProperty` across subproperties, inverses, and endpoint equality, retrying with disjoint witnesses or falling back to Horn on overflow (roadmap [item 1670](../ROADMAP.md)). |
| Counting rule lookup and replay | Indexes maximum, lazy cardinality, and qualifier rules by role (and holder in rooted tables of 128+ rows). Late edges replay only matching clauses, and `Eq` looks up admissible partners ([counting](../specs/F24-owl-classification/SPEC.md#item-1229-at-most-restrictions-at-constants), [equality lookup](../specs/F24-owl-classification/SPEC.md#equality-partners-from-the-blocked-shapes-item-1521)). |
| Datatype solver and diagnostics | Polls cancellation and deadlines at most 1,024 visits apart during search and membership scans. `SPARKLES_ROOTED_MARKER_DIAG=1` (or `2` with pairs) logs ground-marker deficits, `SPARKLES_TIERD_DATA_DIAG=1` logs datatype attempts, and `DLTRACE` traces Tier D inferences. |

Counting handles number restrictions and functional, inverse functional, disjoint, and asymmetric object properties, charging 1 work unit per 16 scanned candidate entries. Rooted runs without counting allow 524,288 conclusions or 32 per visible named class, whichever is larger. Counting lookups fall back to ordered scans for small tables, dense matches, or memory refusals, charging skipped rows to the work bound, and `Eq` keeps scans when self restrictions or irreflexive roles are present. When self-restriction retries use globally disjoint witness classes, non-EL self and reflexive axioms are left out and reported, whereas an ontology where EL already took a self or reflexive axiom falls back to Horn while keeping that EL axiom.

Bounded counting and rooted attempts use deterministic scheduling, can retry with fewer rules, and report omitted axioms. Edits reuse eligible unrooted Tier D contexts (including counting runs with unchanged counting tables), whereas rooted runs and counting-fallback attempts rebuild after edits. Rooted marker repair delivers conditional ground facts to registered individual contexts using filtered returns whose bodies hold neither constant nor constant-successor literals; local universals reuse live ground markers, rooted runs without counting drop subsumed conclusions, pure top-universal rules share across constants, and subsumed products and tautologies are dropped before admission. Item 1220 tracks the residual proof, items 1690 and 1691 track quiet Intel confirmation, items 1705, 1706, and 1715 cover large frontiers, failed rooted attempts, and multi-case universal-property work, and item 1410 uses a forced rooted diagnostic arm for its two files.

In counting runs, a loop makes an element its own neighbour so maxima count it beside successors (plus predecessors in unrooted runs, and named individuals or looping successor terms in rooted runs), giving unrooted minimum witnesses holder-local inequalities and omitting number-order rewrites. Rooted counting applies qualified and unqualified maxima at local elements, named individuals, and successor terms, supports simple irreflexive roles and loop detection across subroles and inverses, lowers Nom's depth-4 bound when required by the constant ID space, and filters the first 4,096 fresh choices of ground products for containment in non-promoting contexts.

`complete` holds only when the taxonomy is complete for the whole input ontology (like HermiT), whereas `completeForTaken` reports completeness for accepted axioms (like ELK). Classification reads assertions alongside terminology by default across all surfaces, storing terminology-only (`assertions: false` or `--no-assertions`) and assertion-inclusive runs in separate slots for incremental reuse. Unread logical assertions (`assertion-not-read`) and unmapped triples (`unmappedTriples`, up to 100 listed) mark runs incomplete, and `--strict` or `strict: true` refuses incomplete runs with HTTP 422 `classification-incomplete`. `partial` (`--partial`, CLI exit 2) returns proven subsumptions, `incomplete` class lists, and consistency when EL, Horn, or disjunctive runs hit deadlines, cancellation, or memory budgets after saturation starts (never cached or written to graphs). With `SPARKLES_ROOTED_MARKER_DIAG` enabled, a stop during the post-saturation marker pass still ends with `Error::Cancelled` or `Error::Timeout` even under `partial`. The post-run modules pass that computes `incomplete` charges its index and extractions against the saturation budget and pool grant (`Stats::coverage_memory` for pass peak, `Stats::peak_memory` for admitted peak), polls deadlines and cancellation during indexing, and in `partial` mode answers a refusal by marking every class incomplete with `coverageStopped` set. The Ontology Workbench exposes deadline, `partial`, and `expansion` controls, marks partial hierarchies and open classes, and separates `unknown` consistency from `consistent` and `inconsistent`. Integer, decimal, and rational literals compare at exact arbitrary precision under memory and deadline controls.

Rooted classification reduces each object key with `m` object properties over `n` names to class axioms, scoping to `s` subjects when a named enumeration bounds the key class. For at least two subjects, pair encoding generates `m(s − 1) + (mn + 1)s(s − 1)/2` inclusions and factored encoding generates `n + s(m + 1)` (fewer subjects generate none). Every key uses pair encoding while all fit the axiom limit, shifting to factored encoding largest saving first until the total fits, with deterministic content-based tie-breaking ([comparison](../benchmarks/el-classification/RESULTS.md#object-key-encoding-per-key)). Retained rooted rewrites treat a universal existential's filler as empty when placed in bottom or in a nominal smaller than an asserted pairwise-different set, keeping Horn or EL results when every generated axiom is taken and no disjunctive axioms remain while hiding fresh internal classes and the hub individual. Explicit named enumerations bound object-key subjects while shared values still range over all named individuals; universal-property value restrictions simplify to `owl:Thing`, and the root skips promoted clauses already subsumed by a live root clause ([F24](../specs/F24-owl-classification/SPEC.md#recovered-bounds-after-repaired-selection)).

Rooted and counting runs use datatype checker clauses for restrictions and positive or negative data assertions beside functional, inverse functional, and cardinality object-property axioms, letting nine ORE 2015 DL development files (including `ore_ont_1445`, `ore_ont_3231`, and `ore_ont_15273`) classify completely and match HermiT (taking up to ~163 ms on one thread versus 32 ms for Horn, while two counting-bound overflow files take up to ~539 ms). Data and mixed keys use exact datatype values with singleton positive witnesses through data subproperties, using direct clause generation for large single-property exact integer or string components while keeping pairwise clauses for maxima of one where needed and preserving fallback coverage reports outside supported shapes ([F24](../specs/F24-owl-classification/SPEC.md#the-datatype-checker)).
>>>>>>> theirs

![Resource explorer Why panel explaining Alice's inferred Person type and highlighting premises](../images/explore-why.png)

## Configuration and usage

| Topic | Reference |
|---|---|
| Materialization, imports, RDFS on read, and query-time reasoning | [Input graphs](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning) |
| Explanations, diffs, justifications, and fast paths | [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Reasoning fast paths](../internals/OPTIMIZATIONS.md#reasoning-and-owl-classification-fast-paths) |
| OWL 2 classification, SHACL, ShEx, and schema discovery | [OWL 2 classification](owl-classification.md), [Validation and schema](validation.md), [Ontology API](../API.md#ontology) |

## Known gaps

OWL classification and validation limits live in [OWL 2 classification](owl-classification.md#known-gaps) and [Validation and schema](validation.md#known-gaps).

| Area | Current limitation | Roadmap |
|---|---|---|
| Datalog and OWL 2 RL | Existential heads await the restricted chase; standalone `?-` queries belong to item 72. Demand binds only the first column of 3+ column relations, generalized-fact proofs are absent, and Datalog cannot include OWL rule sets. `owl-rl` caps chains at 2–3 and keys at 1–2, omits `eq-ref`, and runs 94/102 W3C OWL 2 RL verdicts. | [Items 72, 517, 839, 1102, 1108, 1109, 1740](../ROADMAP.md) |
| Incremental materialization | Derived facts write to `urn:x-sparkles:inferred` without a persistent canonical derived layer. Non-monotonic rules, blank nodes, derived or multi-graph lists, and history-free compactions recompute in full; small-update overhead and deletion-fallback accounting remain open. | [Items 9, 53, 815, 816, 837, 938, 941, 942, 944, 945](../ROADMAP.md) |
| Query-time reasoning and OWL 2 QL | OWL 2 QL does not factor hierarchies into `VALUES` when reflexive properties, `owl:Thing` left-hand inclusions, or datatype existentials are present, and rechecks edited ontologies on the next query. `auto` checks freshness rather than cost, `DESCRIBE` is refused under demand, universal rules invalidate demand caches on every commit, and incremental demand views remain open. | [Items 9, 19, 190, 193, 910, 1222, 1740](../ROADMAP.md) |
| Explanations and witnesses | Provenance-based inferred visibility is unbuilt, witness builds have high overhead and rebuild on reload, non-plain lists and certain rules truncate witnesses, query cells lack **Why?**, and `why_empty` omits unbound targets. | [Items 18, 285, 286, 555–557](../ROADMAP.md) |

## Roadmap

Core design specifications include [C02](../specs/C02-schema-discovery.md), [C31](../specs/C31-checks-and-protected-merges/SPEC.md), [F16](../specs/F16-materialization-at-scale.md), [F17](../specs/F17-query-time-reasoning.md), [F18](../specs/F18-explanations-and-entailment-diffs.md), [F21](../specs/F21-ontology-api.md), [F23](../specs/F23-reasoner-core/SPEC.md), [F24](../specs/F24-owl-classification/SPEC.md), [G02](../specs/G02-shex/SPEC.md), [G03](../specs/G03-shaclc.md), and [U12](../specs/U12-ontology-workbench/SPEC.md). Priorities live in the [central roadmap](../ROADMAP.md).

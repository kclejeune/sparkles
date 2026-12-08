---
description: Incremental RDFS, OWL 2 RL, Jena rules and Datalog, query-time reasoning, OWL 2 classification, and SHACL and ShEx validation.
---

# Reasoning and validation

Sparkles derives inferred facts through incremental RDFS, OWL 2 RL, Jena, Datalog, and SHACL or SPIN rules alongside query-time RDFS rewriting, OWL 2 QL rewriting, and demand derivation. It also ships an OWL 2 axiom model, concurrent OWL 2 classifier, SHACL 1.2 and ShEx 2.2 validators with incremental write guards, schema discovery, shape drafting, and openCAESAR and OML support. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

| Section | Topics |
|---|---|
| [Reasoning](#reasoning) | Incremental materialization, RDFS on read, OWL 2 QL rewriting, demand derivation, Datalog rules, explanations, and diagnostics. |
| [SHACL rules](#shacl-rules) | `shacl-af` triple and SPARQL rules, SPIN rules, ordering, and fixed-point execution. |
| [SHACL](#shacl) and [ShEx](#shex) | SHACL Core, SPARQL, 1.2, SHACLC, and ShEx 2.2 validation engines. |
| [OWL 2 ontologies](#owl-2-ontologies) | Axiom API, functional and Manchester syntax, OWL 2 classification, kept reads, DL Query, and ROBOT commands. |
| [Write-time validation](#write-time-validation) and [Gate suite validation](#gate-suite-validation) | Incremental commit guards and bounded Rust gate-suite checks. |
| [Schema discovery and drafted shapes](#schema-discovery-and-drafted-shapes) | Exact class and predicate profiles, VoID reports, schema diffs, and automatic SHACL and ShEx drafting. |
| [OML and openCAESAR models](#oml-and-opencaesar-models) | Classifying and serving openCAESAR OWL exports and Fuseki configs. |

An asserted RDF graph can feed query-time rewriters, demand derivation, incremental materialization, or the concurrent OWL 2 classifier depending on the expressivity and latency profile required.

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

Inferences can be materialized and maintained incrementally or derived on demand at query time. Shapes validate on request, on every commit, or inside controlled gate suites, and schema discovery summarizes exact graph structure.

### Reasoning

#### Materialization and incremental maintenance

| Area | Behavior and scale |
|---|---|
| Profiles and scale | `sparkles-reasoner`, `/$/reason`, and `sparkles infer run` materialize RDFS, OWL 2 RL, and Jena rule programs directly from compressed indexes so memory scales with derived facts. On 16 cores, LUBM(1000) under RDFS (138M triples) materializes in 91 s at 15.2 GiB RSS ([F16](../specs/F16-materialization-at-scale.md#outcome), [BENCHMARKS.md](../BENCHMARKS.md)). |
| OWL 2 RL scope and verification | `owl-rl` covers OWL 2 Profiles §4.3 tables and reports `false`-conclusion rules through diagnostics. Literal values decide `dt-type2`, `dt-eq` and `dt-diff` for keys, inverse functional properties, `owl:hasValue`, `isDType` and three literal checks, `eq-ref` is omitted, and chains and keys have size limits ([F23](../specs/F23-reasoner-core/SPEC.md#literal-value-equality)). |
| Closures and columnar tier | Transitive relations, `rdfs:subClassOf`, `rdfs:subPropertyOf`, and `owl:sameAs` run via SCC-condensation and union-find closure operators in 4M-fact batches, storing derived facts in a dense columnar tier at ~52 bytes per fact including indexes (down from ~135 bytes; ~2% incremental LUBM(100) cost in roadmap [item 938](../ROADMAP.md)). |
| Concurrency and incremental updates | Runs merge in parallel on a FIFO pool (`--reason-threads`, default half of cores), stop with `inferred-limit` past 50M derived triples (`--max-inferred`, `--reason-max-inferred`, `maxInferred`), enforce `ReasonOptions::max_memory`, and update incrementally via the shared fixed-point operator. |
| Inputs, freshness, and diagnostics | Reads the default graph or named data and ontology graphs, follows `owl:imports` via Jena location maps (`imports: fetch`; [API.md](../API.md#input-graphs-and-imports)), tracks staleness per input commit via `GET /$/reason/{ds}`, `/$/stats`, and `Sparkles-Inferences`, and runs 19 inconsistency checks at `GET /$/reason/{ds}/diagnostics` or `sparkles infer --check`. |

In the Nemo reference comparison, materialized closures match Nemo triple for triple across LUBM, OWL2Bench, and the checked W3C OWL 2 RL cases ([reference comparison](../benchmarks/reasoning/README.md#the-owl-2-rl-reference)). OWL2Bench 5-university OWL 2 RL materializes in 44 s at 9.5 GiB RSS ([results](../benchmarks/reasoning/RESULTS.md#owl2bench)). During semi-naive fixpoint evaluation, Union-Find canonical `owl:sameAs` compression (`equiv.rs`) is active by default and holds equivalence cliques in O(k) memory instead of materializing O(k²) pairs in the derived tier, restarting cleanly without compression when edge cases such as merged literals or rule constants arise. Programs with non-monotonic rules or rules constructing RDF lists fall back to join evaluation.

Literals compare by their data values under the OWL 2 datatype map. `"01"^^xsd:integer`, `1` and `1.0` are one value, `1` and `"1.0E0"^^xsd:double` are two, and date-times with a timezone compare as instants. The rules for keys, inverse functional properties and `owl:hasValue` state each literal value of their properties in canonical form too, which is `dt-eq` followed by `eq-rep-o`, so `prp-key`, `prp-ifp` and `cls-hv2` join values rather than terms. `isDType` decides `dt-type2` from the value, and the diagnostics report two different values of a functional property, of a restriction to one value or of one `owl:sameAs` class, which is `dt-diff` with `eq-diff1`. These three checks read at most 262,144 candidate pairs, and pairs of equal values count toward that cap, so a check reported `truncated` with no findings does not establish that the data are consistent. Neither `dt-type2` nor `dt-eq` is stated for every literal, and `dt-diff` is never stated, so the closure holds no fact per literal or per pair of literals. Rule bodies of 3 or more atoms use 16-binding sampled planning when cheaper than statistics, cutting 5-university OWL2Bench rule evaluation from 51.7 s to 29.9 s at 1 thread and 12.6 s to 9.6 s at 20 threads ([results](../benchmarks/reasoning/RESULTS.md#sampled-rule-body-planning); limits in roadmap [items 944 and 945](../ROADMAP.md)).

Incremental updates maintain transitive and equivalence closures with operators, track changed explicit RDF lists per list, and retain only derived facts in memory (41% to 47% of full-closure memory on LUBM), reporting signed `+1`/`-1` inferred deltas via `ReasonOptions::inferred_change`. Non-monotonic rules, blank-node creation, derived RDF lists, RDF list triples moved across input graphs, branching explicit lists whose competing objects change across multiple input graphs, changed input graphs, or deletions exceeding the maintenance allowance (4 matched rule instances per closure fact and 1× closure heap, with floors of ~1M instances and 64 MiB) fall back to full materialization. `--auto-reason` or `PUT /$/reason/{ds}/auto` re-runs materialization automatically when inputs change. Diagnostics check every `false`-conclusion OWL 2 RL rule without proving consistency.

Each fetched `owl:imports` document commits independently. Sparkles reserves space to record its IRI before loading it, and persistent datasets keep successful load names in `reasoning-imports.json` until a durable materialization record includes each name. Runs over different inputs leave unrelated names in the journal. Each run remembers the import record seen before loading triples, checks the latest record under the store writer, retains pending names while another run could still publish without them, and reports `superseded` if a later materialization or clear publishes metadata first. The RDF writer orders these operations, including a clear removing zero triples, retiring pending loads observed under the writer while preserving later loads and replacements of the same IRI. On restart, Sparkles restores an interrupted load's provenance only if its reserved commit recovered, and backups capture this history alongside the snapshot so a `refreshImports` retry can replace a document even after an out-of-memory failure.

#### Query-time reasoning and Datalog rules

| Mode or feature | Behavior and selection |
|---|---|
| RDFS on read | Enabled via `/$/rdfs/{ds}`, `serve --rdfs`, or `query --rdfs`. Query rewriting matches Fuseki's `--rdfs` and Jena's `ja:DatasetRDFS` across 55 fixture queries without injecting registered property functions ([API.md](../API.md#rdfs-on-read)). |
| Demand derivation | `reasoning=demand` derives needed facts at query time for RDFS, RDFS simple, OWL 2 RL, or Jena rules (including backward rules) without materializing, emitting `Derive` nodes and using closure operators, union-find for `owl:sameAs`, unless `SPARKLES_DEMAND_CLOSURES=0` ([API.md](../API.md#query-time-reasoning), [F17](../specs/F17-query-time-reasoning.md#outcome)). |
| Automatic choice (`auto`) | `reasoning=auto` reads a fresh matching materialization or falls back to demand derivation ([API.md](../API.md#automatic-choice)). Fuseki `jr:ruleMode` maps to `auto` (`@hybrid jena .`), `demand`, or materialized ([G08](../specs/G08-fuseki-configuration.md#rule-modes-and-query-time-reasoning)). |
| OWL 2 QL rewriting | The `owl-ql` profile rewrites queries with PerfectRef against OWL 2 QL axioms so existential restrictions answer unprojected variables, falling back to `owl-rl` with a warning past `budget.maxUnion` ([API.md](../API.md#owl-2-ql-rewriting)). |
| Hybrid rules | `@hybrid jena .` splits nested backward rules for query-time evaluation instead of flattening into forward rules, refusing unsupported functors, side-effect builtins, `noValue`, unbound heads, or deep nesting ([F17 §5.2](../specs/F17-query-time-reasoning.md#52-hybrid-rules)). |

Select reasoning modes via HTTP `reasoning`, CLI `--reasoning`, MCP `reasoning`, Rust `ReasoningMode` or `Dataset::inference_view`, or the UI query **Options** menu. Materialization, demand derivation, OWL 2 QL rewriting, and bounded entailment analysis reserve memory from the configured query pool alongside ordinary queries and incremental views. A nested reasoner also counts toward its query's local limit, and retained results keep their credit until released.

![The query page Options menu with Demand reasoning and the RDFS profile selected over a result whose badge reports 322 derived facts](../images/query-reasoning.png)

Demand tables cache per snapshot and view, carrying across commits that touch no rule-read, rule-derived, schema, list, or `owl:sameAs` quads (tables with generated blank nodes remain uncached). A process-wide `--derived-table-cache-mb` budget (default 256 MiB, 64 MiB under `--memory-profile small`, `0` disables; Rust `sparkles_reasoner::tables::set_capacity` and `tables::snapshot`; visible in `/$/stats` and `/$/server/memory`) bounds calibrated retained-byte estimates across deduplicated shared tables and chunks, spare vector capacity, local-term buffers, cache-key strings, hash-table capacity, and allocator metadata, preferring unborrowed entries for eviction and tracking caller-held evicted tables until dropped. Embedded query providers implement `ReasoningSession::intensional` returning `Result<bool>` and `AnalysisContext::new` returning `anyhow::Result<Arc<Self>>` so memory reservation failures propagate cleanly.

Rule files support declared Datalog relations (`.decl name(col, …)`), `not` negation, `head :- body.` clauses, and `_` or `?_` wildcards ([C24 §6.2](../specs/C24-json-query-languages.md#62-syntax), [F23](../specs/F23-reasoner-core/SPEC.md#rule-ir)). Relations stay internal rather than writing RDF and work across materialization, query-time reasoning, explanations, witnesses, and why-not. Programs must stratify without negative recursion, cannot include OWL rule sets, run without closure operators, maintain incrementally when negation-free, and bind the first column of 3-or-more-column relations during demand.

```text
.decl chain(x, h, rest, y)
chain(?x, ?h, ?r, ?y) :- (?h owl:propertyChainAxiom ?l), (?l rdf:first ?p), (?l rdf:rest ?r), (?x ?p ?y).
chain(?x, ?h, ?r2, ?z) :- chain(?x, ?h, ?r, ?y), (?r rdf:first ?p), (?r rdf:rest ?r2), (?y ?p ?z).
(?x ?h ?y) :- chain(?x, ?h, rdf:nil, ?y).
```

#### Explanations, entailment diffs, justifications, and witnesses

| Diagnostic | Behavior and interfaces |
|---|---|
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
| **Disjunctive Tier D** | Unions, complements, left-hand object universals, self restrictions, reflexive properties, supported data restrictions, domains, ranges, functionality, and datatype definitions (plus disjoint data properties and left universal/max/exact data restrictions in unrooted attempts). | Active by default up to 384 conclusions/class (min 2,097,152, `dl_attempt_work`) and single-thread width 1,048,576 (`dl_attempt_width`) with minimized property-chain automata. Overflow falls back to Horn (`dl_over_budget`, `dl_attempt_over`; roadmap [item 1011](../ROADMAP.md)). |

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

Datasets cache the latest unrestricted classification across four slots (terminology-only vs. assertion-inclusive, default vs. EL-only) under a shared 1 GiB LRU cap (~74 MB for GO), reusing unaffected contexts and conditional worlds on eligible EL, Horn, and unrooted disjunctive edits (`Stats::peak_memory` and `Stats::memory` report heap estimates). Assertion-inclusive slots maintain a memory-admitted multiplicity map, derive assertion deltas from the commit log when compatible, and reuse cached terminologies across assertion-only commits. On eligible class-axiom or named-individual assertion edits, a kept EL run patches normalized axioms and its index in place (~20 bytes per axiom, 8 bytes per interned expression, 4 bytes per individual) and invalidates contexts by changed expressions; edits touching keys, data properties, datatypes, anonymous individuals, role ranges, negative self-restriction transitions, or universal-role indexes still rebuild in full (roadmap [item 1365](../ROADMAP.md)). Tier D pre-admits clause-store, literal-interner, context-state, and product-table growth and sizes discretionary Horn and Tier D budgets from logical input size independently of thread count. `GET /$/ontology/{ds}/classification` and kept-classification methods in Rust, Python, Node.js, and JVM accept `assertions` and the EL-only selector to return bounded named-class parents, equivalents, unsatisfiability, and warnings pinned to exact commits without re-running classification. Entity reports and axiom listings read the kept terminology slot via `classification=kept`, JVM pinned views and read transactions read at their own commit, and Browse and Workbench class frames page emitted taxonomy axioms on demand. Item 1339 tracks typed Python and Node.js selectors, and items 1380 and 1381 track classifier-backed property and individual entailments and explanation links. Multi-threaded saturations outside Tier D steps keep worker threads warm for two seconds between jobs (retaining thread stacks and allocator heaps during that window), while stepped runs spawn dedicated threads per saturation. On the quiet Intel benchmark host `atlas`, GO classifies in 77 ms and ChEBI lite in 393 ms on 8 threads (3.1× to 20× faster than ELK and faster than Konclude), 47 ORE 2015 DL Horn-with-individuals ontologies classify 11.5× faster than Konclude on 1 thread and 11.9× faster on 4 threads by geometric mean (matching HermiT on 44/44 and Konclude on 3/3), and `ore_ont_8737` (2.5M existentials) classifies in 1.39 s on 4 threads ([results](../benchmarks/el-classification/RESULTS.md)). On the 384-input ORE 2015 DL held-out and final parity sweep (Phase 8 on Boat), all 249 complete runs match Konclude (249/249) and all 236 HermiT-completed runs match HermiT (236/236) with zero soundness mismatches while 132 partial inputs and 1 timeout remain open under item 603. Direct file commands (`sparkles ontology classify|check FILE`) parse RDF/XML, Turtle, N-Triples, N3, and `.ofn` directly in memory on multiple threads (ChEBI lite `.ofn` in 1.13 s).

Long-running classifications such as SNOMED CT execute as built-in `classify` durable jobs claimed exclusively by the server worker. Each job classifies its starting head (including assertions unless the payload sets `assertions` to `false`), renews its lease while running, stops cleanly on cancellation or drain, retries after interruption, replaces the target graph with the taxonomy and provenance, checkpoints commit and assertion mode, and updates the matching kept slot when unrestricted. `PUT /$/ontology/{ds}/auto` schedules debounced runs after commits, coalescing incoming commits and never reclassifying its own taxonomy commit ([automatic classification](../API.md#automatic-classification)). Persistent datasets and branches persist each retained slot in a checksummed `SPKCLSF` version 1 file and reload it on demand after restart; a compatible automatic run reuses across restart while the next edit rebuilds mutable classifier state.

##### Concurrent OWL 2 EL, Horn-SHIQ, and bounded DL classification

The [classification report](../benchmarks/el-classification/RESULTS.md#result-index) indexes earlier comparisons of these rule sets and the runs that qualified bounded counting and rooted reasoning. The current classifier selects the rules from the input.

![The ontology editor showing asserted and classifier-inferred class trees side by side](../images/ontology-inferred.png)

#### DL Query, ROBOT pipelines, and Workbench editor

| Surface | Capabilities |
|---|---|
| DL Query | `ds.ontology().dl_query()`, `POST /$/ontology/{ds}/dl-query`, bindings (`dl_query`/`dlQuery`), `sparkles ontology dl-query`, and MCP `ontology_dl_query` answer equivalents, direct and inferred superclasses or subclasses, and instances for Manchester, functional-style, and JSON expressions. |
| ROBOT-compatible commands | `sparkles ontology reason`, `reduce`, `relax`, and `materialize` mirror ROBOT 1.9.11 flags, defaults, exit codes, and single-process chaining over files (`--input`) or databases (`--loc`), writing `.ofn`, `.owx`, `.omn`, `.obo`, `.json`, `.owl`, `.ttl`, or `.nt` (optionally gzipped). |
| Ontology editor | `/ui/workbench/ontology` provides class, property, and individual trees, Manchester frames, annotation, header, and usage editors, side-by-side inferred trees, IRI policies, `If-Match` dry-run previews, session branches, commit-reverting undo/redo, live change-feed reload, and a **DL Query** tab ([U12](../specs/U12-ontology-workbench/SPEC.md#outcome)). |

OWL 2 EL DL Query expressions saturate incrementally against the matching kept taxonomy (reusing the assertion-inclusive slot for instance queries), where `elOnly` or `el_only` restricts classifier axioms to OWL 2 EL. Expressions outside OWL 2 EL fall back to demand OWL 2 RL over an in-memory copy in default mode and return an invalid-request error when `elOnly` is enabled. Every response reports the engine, `elOnly` mode, completeness, and excluded axioms.

Lossy ROBOT outputs (`.omn`, `.obo`, `.json`) log a stderr warning when axioms cannot be represented, and `sparkles ontology classify` and `axioms` also accept `--format owx`, `omn`, `obo`, or `obographs`. For ROBOT parity, `materialize` accepts `--create-new-ontology true` without adding axioms and accepts and ignores `--remove-redundant-subclass-axioms` and `--annotate-inferred-axioms`. With `--reasoner ELK`, outputs match ROBOT axiom for axiom on GO and ChEBI lite ([ROBOT comparison](../benchmarks/el-classification/RESULTS.md#robot), [materialize results](../benchmarks/el-classification/RESULTS.md#materialize)), and `--reasoner hermit|jfact` enables strict completeness by default.

```sh
sparkles ontology reason --input go.owl \
  materialize --term BFO:0000050 \
  reduce --output y.owl
```

![The DL Query tab answering a Manchester class expression beside the Professor frame](../images/ontology-dl-query.png)

### Write-time validation

SHACL and ShEx guards validate the state a write would commit. Manage local databases with `sparkles settings validation status`, `set`, and `disable` or the top-level `sparkles validation` flags ([local CLI examples](../USAGE.md#managing-the-write-time-guard)). Configure either or both guards through [the validation API](../API.md#write-time-validation) or `serve --validate`. Each guard carries its own mode and baseline, combined reports preserve configuration order, and ShEx guards can combine a file (resolving imports at setup) with ShExR in named graphs.

```mermaid
flowchart TD
    write["Candidate Write State"] --> valid{"Guard config and schema digest valid?"}
    valid -->|"no"| failClosed["Refuse Write (Fail-Closed)"]
    valid -->|"yes"| local{"Affected focus nodes or typings localized?"}
    local -->|"yes"| inc["Incremental SHACL and ShEx Check"]
    local -->|"no, or shapes changed"| full["Full Graph Validation"]
    inc --> viol{"Violations found?"}
    full --> viol
    viol -->|"no"| commit["Commit Write"]
    viol -->|"yes, reject mode"| reject["Refuse with HTTP 422"]
    viol -->|"yes, warn mode"| warn["Commit and Report Findings"]
    viol -->|"yes, grandfather mode"| base{"New violation vs baseline?"}
    base -->|"yes"| reject
    base -->|"no"| commit
```

| Guard aspect | Behavior |
|---|---|
| Modes and fail-closed safety | `reject` refuses invalid writes with HTTP `422`, `warn` commits with findings, and grandfather mode blocks only new violations. `--no-validate` marks local writes `unvalidated`; failed loads fail closed. |
| Incremental checking and digests | Standalone guards store counts in `validation-status.json`, skip unrelated writes, validate localized focus nodes or ShEx typings, and fall back to full validation when shapes change or impact is large. |
| Nested editing forms | Shape-driven UI editing forms edit nested blank-node children, SHACL 1.2 lists, and `sh:or`/`sh:xone` alternatives in one guarded commit ([nested forms](../visualization/README.md#nested-forms-lists-and-alternatives)). |

Metrics and timings appear in `sparkles_validation_*`, access logs, and `sparkles stats`. Full validation also triggers when computed predicates cannot localize. ShEx schemas copied into the dataset verify their digest before install or reuse; legacy configurations without digests run a full locked validation on open until re-saved.

In Explore, the validation overlay badges SHACL violations on drawn nodes and previews dry-run updates that satisfy the active write-time guard ([The validation overlay](../USAGE.md#the-validation-overlay)).

![The resource explorer with SHACL violation badges on drawn nodes, the severity legend and a suggested-fix preview checked against the write-time guard](../images/validation-overlay.png)

### Gate suite validation

The Rust gate runner (`sparkles::gate`) validates candidate changes against pre-change pinned or inline SHACL shapes, ShEx schemas, and standalone SPARQL checks ([C31](../specs/C31-checks-and-protected-merges/SPEC.md#outcome)).

| Property | Guarantees |
|---|---|
| Strict isolation | Embedded SHACL queries read only the candidate default graph (refusing `GRAPH`, `FROM`, `FROM NAMED`, and `SERVICE`), and gate ShEx schemas refuse `SERVICE`, semantic actions, and fixed blank-node selectors. |
| Required checks on protected branches | Protected branches require pinned gate suites on every merge under the writer lock and finite budgets, refusing failures unless overridden by an administrator for exact branches and heads ([API.md](../API.md#required-gate-suites)). |
| Cooperative deadlines and budgets | Enforces the earliest deadline across parsing, compilation, scanning, and probing, bounds produced rows, memory, and retained diagnostics, and excludes materialized inferences on asserted-only checks. |

Embedded SHACL checks also reject malformed targets, conflicting blank-node expression forms, and non-Boolean `sh:deactivated`, while gate ShEx schemas read candidate data (including blank-node-named graphs) as the default graph. Timeouts return errors while still blocking on completed violations, and each gated merge writes its run record into the merge commit; a recorded gate run is marked stale whenever the suite, a shapes graph, or a pinned stored query it read changes.

### Schema discovery and drafted shapes

| Capability | Behavior and interfaces |
|---|---|
| Exact schema reports and VoID | `GET /$/schema/{ds}`, `sparkles schema`, and `sparkles::schema` count exact per-graph classes, predicates, distinct subjects and objects, node kinds, datatypes, languages, max multiplicity, `subClassOf` roots and cycles, and `detail=subjectClasses`, separate from RDFS and OWL declarations ([API.md](../API.md#constraints-layer)). |
| Constraints layer, profiles, and diffs | Pairs each class with active SHACL rules (enforced, warn, or on-demand) and Manchester-rendered anonymous axioms. `/$/schema/{ds}/profiles` (`--profiles`, MCP `describe_schema`) summarizes incoming and outgoing predicates ([API.md](../API.md#class-profiles)), and `/$/schema/{ds}/diff` (`--diff`, MCP `diff_schema`) diffs states ([API.md](../API.md#schema-reports-from-statistics)). |
| Shape drafting | `GET /$/schema/{ds}/shapes`, `sparkles schema --draft-shapes`, and MCP `draft_shapes` generate SHACL or ShEx shapes (with query shape maps) from caller-visible profiles using cardinalities, node kinds, datatypes, `sh:class`, `sh:in`, languages, patterns, ranges, inverse shapes, 1-hop blank-node paths, and optional `sh:closed` above a support threshold ([API.md](../API.md#drafted-shapes)). |

Cursor pagination on schema endpoints pins one snapshot, budgets fail instead of truncating, and RDF `Accept` headers or `--format void|turtle` emit VoID descriptions. Reports update incrementally after writes, and datasets above 10M quads ground Ask from index statistics.

### OML and openCAESAR models

Sparkles reads openCAESAR's OWL 2 exports from files or named graphs while following `owl:imports` across graphs. On openCAESAR's Kepler16b sample, the classifier matches Openllet's class taxonomy and individual types (excluding SWRL rule variables) and detects bundle inconsistencies across disjointness, keys, functional properties, universal restrictions, property characteristics, and OWL 2 DL datatypes ([F24](../specs/F24-owl-classification/SPEC.md#oml-and-opencaesar-models)).

`sparkles serve --fuseki-config` runs directly from an openCAESAR `.fuseki.ttl` configuration and serves `owl-load`, `owl-query`, and `owl-shacl` requests against `owl-reason` entailment graphs. Jena `generateRules` files omit angle brackets around `@prefix` IRIs (adding brackets lets `sparkles infer --rules` match Jena's derivations), and DL-safe SWRL rules, enumerations beside keys, and openCAESAR closed-world cardinality checks are not covered.

## Configuration and usage

| Topic | Reference |
|---|---|
| Materialization, imports, RDFS on read, and query-time reasoning | [Input graphs and imports](../API.md#input-graphs-and-imports), [RDFS on read](../API.md#rdfs-on-read), [Query-time reasoning](../API.md#query-time-reasoning) |
| Explanations, entailment diffs, and minimal justifications | [Explanations](../API.md#explanations), [Entailment diffs](../API.md#entailment-diffs), [Minimal justifications](../API.md#minimal-justifications) |
| Reasoning and classification fast paths | [Reasoning and OWL classification fast paths](../internals/OPTIMIZATIONS.md#reasoning-and-owl-classification-fast-paths) |
| SHACL Compact Syntax, ShEx, and ontology API | [SHACLC](../API.md#shacl-compact-syntax-shaclc), [ShEx validation](../API.md#shex-validation), [Ontology](../API.md#ontology) |
| Schema discovery, profiles, and drafted shapes | [Constraints layer](../API.md#constraints-layer), [Schema from statistics](../API.md#schema-reports-from-statistics), [Class profiles](../API.md#class-profiles), [Drafted shapes](../API.md#drafted-shapes) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### Reasoning and validation

Existential heads await the restricted chase (roadmap [item 839](../ROADMAP.md)), and Datalog `?-` queries and comparisons belong to item 72. Demand binds only the first column of 3-or-more-column relations (roadmap [items 1102 and 517](../ROADMAP.md)), explanations through generalized-fact relation derivations find no proof (roadmap [item 1108](../ROADMAP.md)), and Datalog programs cannot include OWL rule sets (roadmap [item 1109](../ROADMAP.md)). `owl-rl` limits property chains to lengths 2 and 3 and keys to 1 and 2 (roadmap [item 517](../ROADMAP.md)), omits `eq-ref`, checks its own rule-test suite against the OWL 2 Profiles tables rather than a vendored W3C OWL 2 RL conformance suite (roadmap [item 520](../ROADMAP.md)), and compares literals by RDF term in `negative-property-assertion`, `same-different` and `all-different` (roadmap [item 1742](../ROADMAP.md)). Transitive demand copies can emit O(n²) pairs on chains (roadmap [item 1222](../ROADMAP.md)). Deletion fallbacks exclude witness preparation from their bound (roadmap [item 815](../ROADMAP.md)) and report the full run's peak memory rather than the abandoned update's higher peak (roadmap [item 816](../ROADMAP.md)).

Semi-naive fixpoint evaluation applies default-on Union-Find canonical `owl:sameAs` compression (`equiv.rs`) to hold equivalence cliques in O(k) memory, while materialized output still writes into `urn:x-sparkles:inferred` without a persistent canonical derived layer or demand-equality reads free of `eq-rep-*` rules (roadmap [item 9](../ROADMAP.md)). Rules with `noValue`, `now`, blank-node creation, or derived RDF lists, list edits that move list triples or change competing objects across multiple input graphs, and first runs after compaction without history recompute in full (roadmap [items 9, 53, and 837](../ROADMAP.md)). Derived-only kept closures make 100-to-10,000-triple OWL 2 RL updates 1.2× to 2.3× slower at 1 thread (roadmap [item 941](../ROADMAP.md)) and first 100-triple RDFS changes 2.6× slower (roadmap [item 942](../ROADMAP.md)), while repeated RDFS changes run 0.85× to 1.08×.

`shacl-af` updates always recompute in full per focus node without query-time reasoning, explanations, or witnesses, with native maintenance following the shared maintenance core (roadmap [items 837 and 958](../ROADMAP.md)).

Under `@hybrid jena`, forward and backward rules share one query-time fixpoint. OWL 2 QL rewriting omits reflexive properties, `owl:Thing` left-hand inclusions, datatype-ranged data existentials, undeclared properties, and named input graphs, scopes existential variables query-wide, and may include non-QL axioms on `owl-rl` fallback (roadmap [item 985](../ROADMAP.md)). `reasoning=auto` uses freshness rather than per-pattern cost estimation (roadmap [item 910](../ROADMAP.md)). Demand caches invalidate on every commit for rules reading all facts (`rdfs4a`/`rdfs4b`, `eq-rep-*` with `owl:sameAs`) and carry per-query schema analysis and equality-stage overhead (roadmap [items 9 and 190](../ROADMAP.md)). `DESCRIBE` is refused under demand reasoning (roadmap [item 193](../ROADMAP.md)). Incremental demand-table maintenance through views, `why` provenance on demand tables, and remaining query-time reasoning phases belong to roadmap [item 19](../ROADMAP.md).

Provenance-based inferred visibility reading witnesses is not built (roadmap [item 18](../ROADMAP.md)). Witness builds carry high time and memory overhead and rebuild after reload (roadmap [items 555 and 556](../ROADMAP.md)), and non-plain lists or `noValue`, `listNotContains`, default-geometry, and head-action rules always produce truncated witnesses (roadmap [item 557](../ROADMAP.md)). Query result cells lack a **Why?** button (roadmap [item 285](../ROADMAP.md)), and `why_empty` abduction does not cover unbound target variables (roadmap [item 286](../ROADMAP.md)).

Recursive SHACL shapes and unanchored SHACL-SPARQL constraints validate in full on every write (roadmap [item 78](../ROADMAP.md)). Only a standalone ShEx guard with a copied schema can restore its cached typing after a clean shutdown. Validation endpoints refuse graph- or triple-restricted callers (roadmap [item 75](../ROADMAP.md)).

Ontology reads do not fetch missing `owl:imports` (roadmap [item 559](../ROADMAP.md)) and lack a dedicated size budget and full cold-read cancellation propagation (roadmap [item 539](../ROADMAP.md)). Classifier-backed property and individual entailments remain planned (roadmap [item 1380](../ROADMAP.md)). XML literal canonical value semantics remain open (roadmap [item 663](../ROADMAP.md)), and ROBOT commands lack `--server` and `--prevent-invalid-references true` (roadmap [items 685 and 687](../ROADMAP.md)).

Rooted classification and counting run within work and memory bounds; bounded attempts can fall back to a smaller rule set and report open classes or omitted axioms, and rooted edits, changed dependency tables, and bound-exceeding attempts can rebuild. The [classification report](../benchmarks/el-classification/RESULTS.md) records per-corpus coverage, diagnostic arms, and timings. Items 603 and 1220 track remaining coverage and proof, items 954, 955, and 1365 track kept index, taxonomy, coverage, and EL patch costs, the [ELK incremental comparison](../benchmarks/el-classification/RESULTS.md#incremental-classification-against-elk-item-793) verifies 300-case EL parity and Atlas timings against ELK 0.6.0, and the [Atlas DL comparison](../benchmarks/el-classification/RESULTS.md#atlas-confirmation) measures reuse and same-tier rebuilds on Horn and counting DL fixtures.

SWRL rules do not execute. Classification counts a rule's triples as unmapped and answers incomplete, whereas transformations in a chained command read SWRL triples as anonymous-individual assertions and count only atom lists as unmapped (roadmap [items 970, 971, and 1302](../ROADMAP.md)). Lenient reads silently skip `owl:AllDisjointClasses` with undeclared members (roadmap [item 973](../ROADMAP.md)), `all-disjoint-classes` hits intermediate-row limits on large lists (roadmap [item 974](../ROADMAP.md)), closed-world cardinality checks, entailment outputs, and OML textual syntax are absent (roadmap [items 975–977](../ROADMAP.md)), and the Jena rule parser requires angle brackets on `@prefix` IRIs (roadmap [item 1020](../ROADMAP.md)).

## Roadmap

Core design specifications for this area are [C02](../specs/C02-schema-discovery.md), [C31](../specs/C31-checks-and-protected-merges/SPEC.md), [F16](../specs/F16-materialization-at-scale.md), [F17](../specs/F17-query-time-reasoning.md), [F18](../specs/F18-explanations-and-entailment-diffs.md), [F21](../specs/F21-ontology-api.md), [F23](../specs/F23-reasoner-core/SPEC.md), [F24](../specs/F24-owl-classification/SPEC.md), [G02](../specs/G02-shex/SPEC.md), [G03](../specs/G03-shaclc.md), and [U12](../specs/U12-ontology-workbench/SPEC.md). Measurements live in [reasoning results](../benchmarks/reasoning/RESULTS.md) and [EL and DL classification results](../benchmarks/el-classification/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) track all remaining reasoning, validation, and ontology items listed above.

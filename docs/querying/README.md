---
description: SPARQL 1.0–1.2 queries and updates, Jena ARQ extensions, federated SERVICE, automatic streaming execution with disk spill, and query explanation.
---

# Querying

Sparkles evaluates SPARQL 1.0, 1.1, and 1.2 queries and updates over compressed quad indexes alongside Apache Jena ARQ extensions, federated `SERVICE` clauses, automatic streaming execution with disk spill, incremental views, and formatting and linting tools. The [capability matrix](../CAPABILITIES.md#capability-status) records delivery status for each area.

| Guide | Scope |
|---|---|
| This page | Conformance, SPARQL 1.0–1.2, aggregate error modes, ARQ extensions, federation, streaming execution, disk spill, and query explanation. |
| [Incremental views and live queries](incremental-views.md) | Z-set table views, SSE live queries, maintained property paths, ordered windows, access grants, budgets, and provenance circuits. |
| [Formats, CLI tools, and editor support](formats-and-tooling.md) | RDF 1.2 and result formats, CLI subcommands, `sparkles fmt`, `sparkles lint`, `sparkles lsp`, and query frontends. |

Every query compiles through one planner to a single physical plan shape that executes eagerly in memory or streams in batches with optional disk spill before serializing directly to the wire.

```mermaid
flowchart LR
    input["SPARQL, GraphQL, and Property Paths"] --> planner["Planner and Cost Estimator"]
    planner -->|"small plan"| eager["Eager Columnar Tables"]
    planner -->|"large scan, grouping, or ASK"| cursor["Streaming Cursor Batches"]
    eager -->|"over budget, spill on"| cursor
    cursor -->|"exceeds memory"| spill["CRC-Checked Disk Spill"]
    spill --> cursor
    eager --> wire["Direct Wire Serialization"]
    cursor --> wire
```

## Standards conformance

Conformance suites run via `mise run test:w3c`, `mise run test:shacl`, and `mise run test:shex` ([DEVELOPMENT.md](../DEVELOPMENT.md)), using a vendored `spargebra` parser ([`vendor/spargebra/PATCHED.md`](../../vendor/spargebra/PATCHED.md)).

| Standard | Coverage |
|---|---|
| SPARQL 1.0, 1.1, and 1.2 | All 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 tests pass. |
| Jena CDTs and ARQ | All 655 composite datatype tests and all ARQ `PropertyFunctions` tests pass. |
| SHACL and ShEx 2.2 | All 98 Core, 20 SPARQL, 8 list, 146 node expression, and SHACLC tests pass; ShEx passes syntax and 99.9% of validation tests. |
| GeoSPARQL 1.1 and Jena | 37 of 44 Oxigraph GeoSPARQL tests pass (7 documented exceptions), Jena spatial tests pass, and Jena client contract tests pass on `sparkles-jena`. |

Evaluation suites also pass under `execution=streaming` (`mise run test:w3c:streaming`), cross-checked against an algebraic reference evaluator.

## SPARQL queries and updates

### Query and update language

| Capability | Coverage |
|---|---|
| SPARQL 1.1 Query and Update | BGPs, `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`, `VALUES`, subqueries, `GROUP BY`, `ORDER BY`, `DISTINCT`, `LIMIT`, `OFFSET`, `EXISTS`, and all 10 update forms. |
| RDF 1.2 and SPARQL 1.2 | Triple terms `<<( s p o )>>`, reification `<< >>`, annotations, base-direction literals (`"x"@en--rtl`), and all SPARQL 1.2 functions. |
| Property paths and built-ins | Breadth-first `p*`/`p+`/`p?` walks, W3C numeric promotion and total `ORDER BY`, XSD casts, ARQ `fn:`/`afn:`/`math:` libraries, and statistical aggregates (`MEDIAN`, `MODE`, `STDEV*`, `VAR*`, `AGG`; [API.md](../API.md#extension-functions-and-aggregates)). |

Pure single-variable `BIND` expressions reuse evaluated values across cursor batches inside a budgeted per-query cache (roadmap [items 293, 1321, and 1322](../ROADMAP.md)). Graph and result serialization formats live in [Formats and tooling](formats-and-tooling.md#rdf-12-and-result-formats).

![SPARQL query editor with a grouped SELECT query, timings, and tabular results](../images/query.png)

### Aggregate errors

When an argument to `MIN`, `MAX`, `AVG`, or `GROUP_CONCAT` evaluates to an error (such as an unbound `OPTIONAL` variable), Sparkles follows one of three modes, defaulting to `jena`. Under all modes, an error makes `SUM`, `AVG`, and `GROUP_CONCAT` unbound, while `COUNT` and `SAMPLE` ignore errors.

| Mode | `MIN`/`MAX` with unbound input | All-error `AVG` | `GROUP_CONCAT` over IRI or number |
|---|---|---|---|
| `jena` | Unbound, matching Jena ARQ. | Unbound. | Uses lexical form. |
| `sparkles` | Bound values decide result. | Unbound. | Uses lexical form. |
| `spec` | `MIN` unbound; bound values decide `MAX`. | Returns `0`. | Unbound. |

```sparql
SELECT ?person (MAX(?age) AS ?oldest)
WHERE { ?person :child ?c . OPTIONAL { ?c :age ?age } }
GROUP BY ?person
```

Configure the mode per request, via CLI flags, at `/$/aggregate-errors/{ds}`, or through library options ([API.md](../API.md#aggregate-errors)).

### Jena ARQ extensions

ARQ syntax extensions are enabled by default and verified against Apache Jena 6.2.0.

| Extension | Capabilities |
|---|---|
| Syntax | `LATERAL`, `p{n,m}` distinct-walk ranges, `CONSTRUCT` with `GRAPH` quad templates, `LET`, `SEMIJOIN`, `ANTIJOIN`, `distinct(…)`, `multi(…)`, and `:p^:q` ([API.md](../API.md#arq-syntax-extensions), [G06](../specs/G06-arq-query-extensions.md)). |
| Composite datatypes | `cdt:List` and `cdt:Map` with equality, ordering, all 16 `cdt:` functions, `FOLD`, and `UNFOLD`. |
| Property functions | `list:member`, `list:index`, `list:length`, `apf:container`/`bag`/`seq`/`alt`, `rdfs:member`, `apf:strSplit`/`concat`/`str`/`splitIRI`/`assign`/`bnode`/`versionARQ` ([API.md](../API.md#arqs-property-functions)). |
| `DESCRIBE` modes | W3C concise bounded descriptions, `scbd`, and `outgoing` with linked-IRI labels and triple or depth caps ([API.md](../API.md#describe)). |

### Federated queries

`SERVICE` and `SERVICE SILENT` follow the server outbound network policy, enforcing public-only defaults on `sparkles serve`, host allowlists, DNS pinning, validated redirects, timeouts, and size caps ([USAGE.md](../USAGE.md#outbound-requests-service-and-load)). Jena's service enhancer prefixes work on `SERVICE` clauses ([API.md](../API.md#service-options-loop-bulk-and-cache), [G10](../specs/G10-service-enhancer.md)): `loop:` runs per solution, `bulk+n:` batches remote calls with single-row retry, `cache:` stores caller-partitioned slices on disk with TTL expiry, `parallel+n:` bounds concurrency, `se:cacheLs`/`se:cacheRm` manage entries, and `urn:x-arq:self` queries the local dataset.

```sparql
SELECT ?item ?label
WHERE {
  ?item a :Product .
  SERVICE <loop:bulk+50:cache:https://catalog.example/sparql> { ?item rdfs:label ?label }
}
```

### Planning and execution

The planner combines persisted subject and bidirectional node characteristic sets, key probes, and algebraic rewrites—single-row constant binding, small-BGP and `VALUES` pushdown into `UNION`, `LIMIT` pushdown into input-free `SERVICE` and text search, equality-linked `OPTIONAL`/`FILTER` joins, `EXISTS` key sets, and block-prefix literal comparisons—to prune intermediate rows ([OPTIMIZATIONS.md](../internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations)).

Automatic execution (the default across HTTP, CLI, Node.js, and JVM; [X05](../specs/X05-streaming-query-execution.md)) streams scans of 1,000+ estimated rows, groupings of 20,000+ rows, plans exceeding half the query memory budget with spill enabled, and `ASK` queries, running smaller plans eagerly. Pass `execution=eager` or `execution=streaming` to override.

```mermaid
flowchart TD
    plan["One plan shape"] --> mode{"execution mode"}
    mode -->|"eager"| eager["Eager · columnar tables"]
    mode -->|"streaming"| cursor["Cursor · pulled batches"]
    mode -->|"auto, the default"| auto{"Large scan, grouping or ASK?"}
    auto -->|"no"| eager
    auto -->|"yes"| cursor
    eager -->|"over budget, spill on"| cursor
    cursor -->|"outgrows memory"| spill["Spill runs and partitions"]
    spill --> files["CRC-checked spill files"]
    files --> results["Results"]
    cursor --> results
    eager --> results
```

Eager and streaming modes share join, grouping, and columnar wire-serialization kernels. Under `execution=streaming`, `ASK`, unordered `LIMIT`, non-`SILENT` `SERVICE`, full-text, history, GeoSPARQL, property paths, and `SERVICE path:search` pull batches under query memory credit and cancel on HTTP client disconnect ([X14](../specs/X14-unified-executor/SPEC.md#outcome)).

In both modes, a merge OPTIONAL tests its condition on chunks of matched pairs. It
keeps a left row with unbound right variables when none of its pairs pass.

![Query page Facets tab brushing join years to insert a triple pattern and FILTER](../images/query-facets.png)

#### Disk spill

Disk spill enables large `ORDER BY` sorts, hash-partitioned `GROUP BY`/`DISTINCT`, hash joins, merge joins, and over-budget eager operators to finish within memory limits ([X08](../specs/X08-disk-spill-and-server-memory.md)). `sparkles serve` enables spill by default; `--spill off` disables it, and `--spill encrypted` seals CRC-checked, unnamed spill frames with AES-256-GCM. Cap per-query and total spill with `--query-spill-mb`, `spill-mb=`, and `--spill-max-mb`.

### Explaining queries

Plan nodes keep identical IDs and shapes across estimated, eager, and streamed plans, and timeout or budget errors return partial plans in `application/x-sparkles+json` ([USAGE.md](../USAGE.md#explaining-a-query), [API.md](../API.md#explaining-a-query)). `POST /{ds}/sparql/explain` flags slow operators, cardinality misestimates, join blowups, late filters, open paths, and budget pressure without a language model, or rewrites notes with a configured `explain` model. Streamed responses enforce `--stream-idle-timeout` (default 60 s) and optional `--stream-transfer-timeout`.

![Plan on pattern overlaying estimated and actual rows beside the execution plan tree](../images/plan-pattern.png)

## Configuration and usage

| Topic | Reference |
|---|---|
| Outbound policy, explain, and CLI workflows | [USAGE.md](../USAGE.md#outbound-requests-service-and-load), [Explaining a query](../USAGE.md#explaining-a-query) |
| ARQ extensions, `DESCRIBE`, and aggregate errors | [API.md](../API.md#extension-functions-and-aggregates), [DESCRIBE](../API.md#describe), [Aggregate errors](../API.md#aggregate-errors) |
| Incremental views, formats, CLI, and editors | [Incremental views](incremental-views.md), [Formats and tooling](formats-and-tooling.md), [editors.md](../editors.md) |

## Known gaps

### SPARQL and formats

Sparkles omits ARQ JavaScript functions (`js:`), `afn:context`, Leviathan `lfn:` functions, the `JSON` query form, `EXISTS { … }` group elements, multi-argument `AGG`, and `shortest(…)` path syntax (roadmap [items 51 and 69](../ROADMAP.md)). `afn:print` and `afn:execTime` are no-ops, and `afn:collation` uses Unicode code-point order. The `SERVICE` cache lacks a dataset HTTP route and Prometheus metrics, and in-flight `SERVICE` calls finish only on response or timeout ([items 1340, 1341, 1349](../ROADMAP.md)).

Exact integer and decimal arithmetic caps at 4,096 digits (non-terminating division keeps 18 digits; `AVG` rounds repeating quotients to 24 fractional digits). Unprofiled joins fall back to distinct-value estimates ([items 454, 697–699](../ROADMAP.md)), and remaining streaming, `LIMIT` hash-build, and floor-cache costs are tracked under [items 947, 952, 1051, 1088, 1125, and 1237](../ROADMAP.md). View and tooling limits live in [Incremental views](incremental-views.md#known-gaps) and [Formats and tooling](formats-and-tooling.md#known-gaps).

## Roadmap

Core design specifications include [G05](../specs/G05-command-line-tools.md), [G06](../specs/G06-arq-query-extensions.md), [G10](../specs/G10-service-enhancer.md), [X04](../specs/X04-linter.md), [X05](../specs/X05-streaming-query-execution.md), [X08](../specs/X08-disk-spill-and-server-memory.md), [X19](../specs/X19-charged-buffers/README.md), and [F13](../specs/F13-incremental-views-and-provenance.md). Priorities and acceptance criteria live in the [central roadmap](../ROADMAP.md).

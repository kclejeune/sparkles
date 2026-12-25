---
description: SPARQL 1.0–1.2 queries and updates, Jena ARQ extensions, federated SERVICE, streaming execution with disk spill, and query explanation.
---

# Querying

Applications querying RDF graphs need standards-compliant SPARQL with predictable memory
use. Sparkles compiles SPARQL 1.0–1.2 and Jena ARQ queries through one planner to eager or
streaming execution over compressed quad indexes. The listed W3C SPARQL suites pass.
Streaming and disk spill are partial (eligible operators only), and Sparkles omits
selected ARQ JavaScript and legacy extensions and JSON queries
([feature index](../FEATURES.md#querying),
[limits](../guides-limitations.md#querying)).

See [incremental views and live queries](incremental-views.md) for Z-set views, SSE, and
provenance, and [formats and tooling](formats-and-tooling.md) for serialization, CLI,
formatting, linting, and LSP.

![Querying pipeline through one planner to collected or streaming execution with disk spill](../images/querying-overview.svg)

## Standards conformance

Sparkles verifies W3C SPARQL, SHACL, ShEx, GeoSPARQL, and Jena suites in both collected
and streaming modes ([conformance tests](../DEVELOPMENT.md),
[parser patches](../../vendor/spargebra/PATCHED.md)):

- **SPARQL 1.0–1.2:** 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 tests pass.
- **Jena CDTs and ARQ:** 655 composite datatype tests and all ARQ property-function tests pass.
- **SHACL and ShEx 2.2:** 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC tests pass; ShEx passes syntax and 99.9% of validation tests.
- **GeoSPARQL 1.1 and Jena:** 37 of 44 Oxigraph GeoSPARQL tests pass (7 documented exceptions); Jena spatial and binding contract tests pass.
- **JSON-LD 1.1:** `mise run test:jsonld` runs the W3C expansion, compaction, flattening, RDF conversion, and framing manifests against the [JSON-LD forms](formats-and-tooling.md#json-ld-forms).

## SPARQL queries and updates

One planner compiles queries and updates to eager tables or streaming batches with
wire-direct serialization.

### Query and update language

- **SPARQL 1.1:** full query algebra, subqueries, aggregates, `LIMIT`/`OFFSET`, `EXISTS`, and all 10 update forms.
- **RDF 1.2 and SPARQL 1.2:** triple terms `<<( s p o )>>`, reification, annotations, directional literals, and SPARQL 1.2 functions.
- **Paths and built-ins:** breadth-first property paths, W3C numeric promotion, XSD casts, ARQ math/string functions, and statistical aggregates ([API.md](../API.md#extension-functions-and-aggregates)).

A per-query cache reuses pure single-variable `BIND` values across batches. See
[RDF 1.2 formats](formats-and-tooling.md#rdf-12-and-result-formats).

### Aggregate errors

Three modes control error handling for min, max, average, and concatenation aggregates
(default `jena`). Errors always leave `SUM`, `AVG`, and `GROUP_CONCAT` unbound, while
COUNT and SAMPLE skip errors.

| Mode | `MIN`/`MAX` with error | All-error `AVG` | `GROUP_CONCAT` on IRI/number |
|---|---|---|---|
| `jena` | Unbound (ARQ) | Unbound | Lexical form |
| `sparkles` | Bound values decide | Unbound | Lexical form |
| `spec` | `MIN` unbound; bound decide `MAX` | `0` | Unbound |

When one of two children lacks an age and the other has `12`, `jena` leaves `?oldest`
unbound while the other modes return `12`:

```sparql
SELECT ?person (MAX(?age) AS ?oldest)
WHERE { ?person :child ?c . OPTIONAL { ?c :age ?age } }
GROUP BY ?person
```

Configure the mode per request, via CLI, at `/$/aggregate-errors/{ds}`, or in library
options ([API.md](../API.md#aggregate-errors)).

### Jena ARQ extensions

ARQ extensions are enabled by default and checked against Apache Jena 6.2.0:

| Area | Supported features | Reference |
|---|---|---|
| Syntax | `LATERAL`, counted walks, `CONSTRUCT GRAPH`, `LET`, `SEMIJOIN`/`ANTIJOIN`, `EXISTS { … }` elements, `distinct(…)`/`multi(…)`/`shortest(…)`, `:p^:q` | [API.md](../API.md#arq-syntax-extensions) |
| Composite types | `cdt:List` and `cdt:Map` equality, ordering, 16 functions, `FOLD`, `UNFOLD` | [spec](../specs/G06-arq-query-extensions.md) |
| Property functions | List, container, and `rdfs:member` access; string, IRI, assign, bnode, and version helpers | [API.md](../API.md#arqs-property-functions) |
| `DESCRIBE` | W3C CBD, `scbd`, and `outgoing` with caps, stored queries, and Rust, Python, Node.js, or Jena callbacks | [API.md](../API.md#describe) |

### Federated queries

`SERVICE` and `SERVICE SILENT` enforce the outbound policy: public-only defaults on the
server, allowlists, DNS pinning, validated redirects, timeouts, and size caps
([USAGE.md](../USAGE.md#outbound-requests-service-and-load)). Jena enhancer prefixes
for looping, bulk batching, caller-partitioned disk caching, parallel calls, and self
queries work on `SERVICE` ([API.md](../API.md#service-options-loop-bulk-and-cache),
[spec](../specs/G10-service-enhancer.md)).

```sparql
SELECT ?item ?label
WHERE {
  ?item a :Product .
  SERVICE <loop:bulk+50:cache:https://catalog.example/sparql> { ?item rdfs:label ?label }
}
```

[SERVICE cache administration](../API.md#service-cache) reports disk usage, limits, and
TTL. Metrics track the first 100 host names individually and group the rest under `$other`.

## Planning and execution

The planner estimates joins from characteristic sets, sampled links, predicate degrees, and
bounded key probes, running dense DP (up to 16 inputs), DPccp (up to 48 inputs), or greedy
ordering for larger groups. Groups above 128 inputs split along shared keys within the
[plan depth limit](../API.md#nesting-limits) ([optimizations](../internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations)).

A single pull executor serves collected and streamed answers using shared hash/merge join,
grouping, and serialization kernels. Automatic mode (`execution=auto`) streams with a
cursor, including initial bindings, when all plan operators support streaming. When no
explicit mode is set, whole-answer consumers collect eagerly. Write transactions collect
eagerly and reject explicit automatic or streaming requests
([policy.rs](../../crates/sparkles-core/src/sparql/policy.rs)).

```mermaid
flowchart TD
    start{"Inside a write transaction?"} -->|"yes"| tx{"Auto/stream?"}
    tx -->|"yes"| refuse["Reject"]
    tx -->|"no"| eager["Collect"]
    start -->|"no"| mode{"Mode"}
    mode -->|"Whole-answer consumer"| eager
    mode -->|"Auto"| cursor["Streaming cursor (incl. initial bindings)"]
    mode -->|"Streaming"| cursor
    eager --> results["Results"]
    cursor --> results
```

Under `execution=streaming`, `ASK`, unordered `LIMIT`, non-silent `SERVICE`, `loop:`
federation request by request, full-text, history, GeoSPARQL, paths, and path search
stream under memory credit and cancel on disconnect ([spec](../specs/X14-unified-executor/SPEC.md#outcome)). **Facets** in the UI
brushes values into filters.

![Query page Facets tab brushing join years into a FILTER](../images/query-facets.png)

### Disk spill

Spill keeps large sorting, hash-partitioned grouping and distinct, hash/merge joins, and
over-budget eager operators within memory limits
([spec](../specs/X08-disk-spill-and-server-memory.md)). Spill is enabled by default on the
server with optional AES-256-GCM frame encryption (`--spill encrypted`) or opt-out
(`--spill off`); see [API.md](../API.md#disk-spill) for per-query and total disk caps.

A spilled `ORDER BY` merges sorted runs holding one frame and its decoded keys per input,
charged to the query budget ([heap audit](../benchmarks/memory/RESULTS.md#external-sort-memory)).
Some order-dependent `DISTINCT` queries cannot spill.

## Explaining queries

Plan nodes keep stable IDs across estimated, eager, and streamed plans. Timeouts and budget
errors return partial plans in `application/x-sparkles+json`
([USAGE.md](../USAGE.md#explaining-a-query), [API.md](../API.md#explaining-a-query)).
The explain endpoint flags slow operators, misestimates, join blowups, late filters, open
paths, and budget pressure without an LLM, or rewrites notes with an `explain` model.
Streams enforce `--stream-idle-timeout` (default 60 s) and optional
`--stream-transfer-timeout`.

A running query reports its operators when it is asked to. `Sparkles-Progress: true` makes each operator's rows, time, processor time, memory and spilled bytes readable at `/$/running/{id}`, as JSON or as events, with a ranking of the slowest operators ([API.md](../API.md#live-query-progress)). `sparkles query --progress` prints the same for a local query. The query page draws the plan of a [query that is still running](../USAGE.md#the-plan-of-a-running-query).

![Plan on pattern overlaying estimated and actual rows](../images/plan-pattern.png)

See [views](incremental-views.md), [formats](formats-and-tooling.md),
[editors.md](../editors.md), and [API.md](../API.md#extension-functions-and-aggregates) for
configuration and endpoint contracts.

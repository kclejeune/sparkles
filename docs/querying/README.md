---
description: SPARQL 1.0–1.2 queries and updates, Jena ARQ extensions, federated SERVICE, automatic streaming execution with disk spill, and query explanation.
---

# Querying

Sparkles runs SPARQL 1.0–1.2 over compressed quad indexes ([capability matrix](../CAPABILITIES.md#capability-status)).

This page covers conformance, SPARQL 1.0–1.2, aggregate errors, ARQ extensions, federation, streaming, spill, and explain. See [Incremental views and live queries](incremental-views.md) for Z-set views, SSE live queries, paths, ordered windows, grants, budgets, and provenance, and [Formats, CLI tools, and editor support](formats-and-tooling.md) for RDF 1.2 and result formats, the CLI, `fmt`, `lint`, `lsp`, and non-SPARQL frontends.

![Querying pipeline through one planner to collected or streaming execution with disk spill](../images/querying-overview.svg)

## Standards conformance

Sparkles verifies W3C SPARQL, SHACL, ShEx, GeoSPARQL, and Jena suites in both collected and `execution=streaming` modes ([conformance tests](../DEVELOPMENT.md), [parser patches](../../vendor/spargebra/PATCHED.md)).

- In SPARQL 1.0–1.2, 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 tests pass.
- In Jena CDTs and ARQ, 655 composite datatype tests and all ARQ `PropertyFunctions` tests pass.
- In SHACL and ShEx 2.2, 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC tests pass, and ShEx passes syntax and 99.9% of validation tests.
- In GeoSPARQL 1.1 and Jena, 37 of 44 Oxigraph GeoSPARQL tests pass (with 7 documented exceptions), and Jena spatial and `sparkles-jena` contract tests pass.

## SPARQL queries and updates

Sparkles compiles queries and updates through one planner to eager tables or streaming batches with wire-direct serialization.

### Query and update language

- SPARQL 1.1 support covers BGPs, `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`, `VALUES`, subqueries, `GROUP BY`, `ORDER BY`, `DISTINCT`, `LIMIT`, `OFFSET`, `EXISTS`, and all 10 update forms.
- RDF 1.2 and SPARQL 1.2 support covers triple terms `<<( s p o )>>`, reification `<< >>`, annotations, directional literals (`"x"@en--rtl`), and all SPARQL 1.2 functions.
- Paths and built-ins cover breadth-first `p*`, `p+`, and `p?`, W3C numeric promotion, total `ORDER BY`, XSD casts, ARQ `fn:`, `afn:`, and `math:` functions, and `MEDIAN`, `MODE`, `STDEV*`, `VAR*`, and `AGG` ([API.md](../API.md#extension-functions-and-aggregates)).

A per-query cache reuses pure single-variable `BIND` values across batches. See [formats](formats-and-tooling.md#rdf-12-and-result-formats).

### Aggregate errors

Three modes control error handling in `MIN`, `MAX`, `AVG`, and `GROUP_CONCAT` (default `jena`). Errors always make `SUM`, `AVG`, and `GROUP_CONCAT` unbound, while `COUNT` and `SAMPLE` skip errors.

| Mode | `MIN`/`MAX` with error | All-error `AVG` | `GROUP_CONCAT` on IRI/number |
|---|---|---|---|
| `jena` | Unbound (ARQ) | Unbound | Lexical form |
| `sparkles` | Bound values decide | Unbound | Lexical form |
| `spec` | `MIN` unbound; bound decide `MAX` | `0` | Unbound |

If one of two children lacks `:age` and the other has `12`, `jena` leaves `?oldest` unbound; `sparkles` and `spec` return `12`:

```sparql
SELECT ?person (MAX(?age) AS ?oldest)
WHERE { ?person :child ?c . OPTIONAL { ?c :age ?age } }
GROUP BY ?person
```

Configure per request, via CLI, at `/$/aggregate-errors/{ds}`, or via library options ([API.md](../API.md#aggregate-errors)).

### Jena ARQ extensions

ARQ extensions are enabled by default and verified against Apache Jena 6.2.0.

- Syntax extensions include `LATERAL`, `p{n,m}` distinct walks, `CONSTRUCT` `GRAPH` templates, `LET`, `SEMIJOIN`, `ANTIJOIN`, `distinct(…)`, `multi(…)`, and `:p^:q` ([API.md](../API.md#arq-syntax-extensions), [spec](../specs/G06-arq-query-extensions.md)).
- Composite datatypes include `cdt:List` and `cdt:Map` with equality, ordering, 16 `cdt:` functions, `FOLD`, and `UNFOLD`.
- Property functions include `list:member`, `index`, and `length`, `apf:container`, `bag`, `seq`, and `alt`, `rdfs:member`, and `apf:strSplit`, `concat`, `str`, `splitIRI`, `assign`, `bnode`, and `versionARQ` ([API.md](../API.md#arqs-property-functions)).
- `DESCRIBE` supports W3C CBD, `scbd`, and `outgoing` with linked labels and triple or depth caps ([API.md](../API.md#describe)).

### Federated queries

`SERVICE` and `SERVICE SILENT` enforce the outbound policy: public-only defaults on `sparkles serve`, allowlists, DNS pinning, validated redirects, timeouts, and size caps ([USAGE.md](../USAGE.md#outbound-requests-service-and-load)). Jena enhancer prefixes work on `SERVICE` ([API.md](../API.md#service-options-loop-bulk-and-cache), [spec](../specs/G10-service-enhancer.md)): `loop:`, `bulk+n:` (single-row retry), `cache:` (caller-partitioned disk slices with TTL), `parallel+n:`, `se:cacheLs`/`se:cacheRm`, and `urn:x-arq:self`.

```sparql
SELECT ?item ?label
WHERE {
  ?item a :Product .
  SERVICE <loop:bulk+50:cache:https://catalog.example/sparql> { ?item rdfs:label ?label }
}
```

[SERVICE cache administration](../API.md#service-cache) reports disk usage and
sets the disk limit and time to live. Metrics group requests by host. The
first 100 host names have their own counters. Further names share `$other`.

### Planning and execution

The planner estimates joins from characteristic sets, sampled links between
sets, predicate degrees and bounded local key probes. It uses rewrites (constant binding, BGP/`VALUES` pushdown into `UNION`, `LIMIT` pushdown into input-free `SERVICE`/text search, equality-linked `OPTIONAL`/`FILTER` joins, `EXISTS` key sets, block-prefix literal comparisons; [OPTIMIZATIONS.md](../internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations)).

For a connected group of more than 128 inputs, the planner links neighbouring
patterns that share a variable and splits the tree along shared keys. When
many branches meet at a `VALUES` block, subquery or `OPTIONAL`, the planner
can join each branch to the hub in turn. A single fully bound `VALUES` row
can split into overlapping groups of columns to keep the plan shallow.
More than 128 disconnected groups combine in balanced rounds. The
[plan depth limit](../API.md#nesting-limits) applies to the resulting tree.

A single pull executor serves collected and streamed answers. Collection asks
for the whole answer. An operator can return one table or supply batches, and
`LIMIT` and `ASK` can stop the input early. A conditional merge `OPTIONAL` can
build an `EXISTS` key set on its first matching batch when the estimated number
of distinct keys pays for the scan and the set fits the query budget.
With a finite `LIMIT`, `ASK` or a produced-row budget, the merge waits for
enough distinct keys to arrive.

Automatic mode (`execution=auto`) streams with a cursor, including queries with initial bindings, when the plan's operators support streaming. When no explicit mode is set, whole-answer consumers such as the local CLI text table collect the full result. Write transactions collect eagerly and reject explicit automatic or streaming requests ([policy.rs](../../crates/sparkles-core/src/sparql/policy.rs)).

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

Eager and streaming share join, grouping, and serialization kernels. Under `execution=streaming`, `ASK`, unordered `LIMIT`, non-`SILENT` `SERVICE`, full-text, history, GeoSPARQL, paths, and `SERVICE path:search` stream under memory credit and cancel on disconnect ([spec](../specs/X14-unified-executor/SPEC.md#outcome)). Merge `OPTIONAL` tests matched chunks and emits an unbound right row if none pass. **Facets** in the UI brushes values into filters.

Hash joins use the shared variables that both inputs always bind as a tuple key.
Merge joins match runs in the common sort order. Unbound values remain compatible
with bound values, and the active graph alone cannot remove a row in `MINUS`.
When the key determines the whole match, `COUNT(*)` can count duplicate rows by
multiplying run lengths or looking up multiplicities without storing every pair.

![Query page Facets tab brushing join years into a FILTER](../images/query-facets.png)

#### Disk spill

Spill keeps large `ORDER BY`, hash-partitioned `GROUP BY`/`DISTINCT`, hash/merge joins, and over-budget eager operators within memory limits ([spec](../specs/X08-disk-spill-and-server-memory.md)). Enabled by default on `sparkles serve`; `--spill off` disables it, `--spill encrypted` seals CRC-checked frames with AES-256-GCM. Cap via `--query-spill-mb`, `spill-mb=`, and `--spill-max-mb`.

A spilled `ORDER BY` sorts and writes runs before merging them. Each merge
input holds one frame and its decoded keys. The query budget covers the
temporary vocabulary hints, the sort positions and the text retained in
each frame. The [heap audit](../benchmarks/memory/RESULTS.md#external-sort-memory)
checks these charges during and after each batch, including deep offsets.

### Explaining queries

Plan nodes keep stable IDs across estimated, eager, and streamed plans, and timeout or budget errors return partial plans in `application/x-sparkles+json` ([USAGE.md](../USAGE.md#explaining-a-query), [API.md](../API.md#explaining-a-query)). `POST /{ds}/sparql/explain` flags slow operators, misestimates, join blowups, late filters, open paths, and budget pressure without an LLM, or rewrites notes with an `explain` model. Streams enforce `--stream-idle-timeout` (default 60 s) and an optional `--stream-transfer-timeout` (unset by default).

![Plan on pattern overlaying estimated and actual rows](../images/plan-pattern.png)

## Configuration and usage

Sparkles documents query flags, endpoints, and tools in [USAGE.md](../USAGE.md#outbound-requests-service-and-load), [API.md](../API.md#extension-functions-and-aggregates), [views](incremental-views.md), [formats](formats-and-tooling.md), and [editors.md](../editors.md).

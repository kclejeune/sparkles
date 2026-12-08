---
description: SPARQL 1.1 and 1.2 queries and updates, Jena ARQ extensions, federation, streaming execution with disk spill, incremental views and formatting tools.
---

# Querying

Semantic Web and enterprise RDF workloads evaluate full W3C SPARQL 1.0, 1.1, and 1.2 queries and updates over compressed columnar quad indexes alongside Apache Jena ARQ extensions and federated `SERVICE` calls. A single cost-based planner compiles queries into streaming execution with CRC-checked disk spill and explicit memory budgets, paired with incremental materialized views and a built-in SPARQL and RDF formatter, linter, and language server. The [capability matrix](../FEATURES.md#capability-status) records delivery status for each area.

| Section | Topics |
|---|---|
| [Standards conformance](#standards-conformance) | W3C, Jena, SHACL, ShEx, and GeoSPARQL test suite coverage. |
| [SPARQL queries and updates](#sparql-queries-and-updates) | Language support, aggregate error modes, ARQ extensions, federation, execution, explain, and incremental views. |
| [Command line](#command-line) | Database subcommands and Jena-compatible file tools in the `sparkles` binary. |
| [Formatter and editor support](#formatter-and-editor-support) | `sparkles fmt`, `sparkles lint`, `sparkles lsp`, and browser formatting. |
| [Configuration and usage](#configuration-and-usage) | Links to CLI, HTTP API, and editor configuration guides. |
| [Known gaps](#known-gaps) | Unsupported ARQ features, numeric and string edge cases, and execution or view limits. |

Every query passes through one planner and compiles to a single physical plan shape that runs eagerly in memory or streams in batches with optional disk spill before serializing directly to the wire.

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

Sparkles runs the W3C and community conformance suites in its own harness through `mise run test:w3c`, `mise run test:shacl`, and `mise run test:shex` ([DEVELOPMENT.md](../DEVELOPMENT.md)). The parser uses a vendored, patched `spargebra` ([`vendor/spargebra/PATCHED.md`](../../vendor/spargebra/PATCHED.md)).

| Standard | Coverage |
|---|---|
| SPARQL 1.1 Query | All 328 W3C tests pass. |
| SPARQL 1.1 Update | All 157 W3C tests pass. |
| SPARQL 1.0 | All 482 W3C tests pass. |
| SPARQL 1.2 | All 269 tests pass. |
| Jena SPARQL-CDTs | All 655 tests of Jena's composite datatype suite pass. |
| Jena ARQ property functions | All of ARQ's `PropertyFunctions` tests pass. |
| SHACL Core and SHACL-SPARQL | All 98 Core tests and all 20 SPARQL tests of the W3C suites pass. |
| SHACL 1.2 | All 8 list constraint tests and all 146 node expression tests pass. |
| SHACL Compact Syntax | Every Working Group test pair reads and writes back to the expected graph. |
| ShEx 2.2 | All syntax, structure, and representation tests of `shexTest` pass, plus 99.9% of validation tests with 42 blank-node label tests skipped. |
| GeoSPARQL 1.1 | 37 of Oxigraph's 44 tests pass with 7 documented exceptions, and tests derived from Jena also pass. |
| Apache Jena | Jena's contract tests pass on `sparkles-jena`, and Jena's HTTP clients are tested against the server. |

Query evaluation tests for SPARQL, CDTs, property functions, and GeoSPARQL also pass under `execution=streaming`. Running `mise run test:w3c:streaming` executes that pass alone and reports which queries fall back to eager execution for operators that cursors do not stream.

A test-only reference evaluator interprets the parsed SPARQL algebra directly to answer every SPARQL 1.0, 1.1, and 1.2 evaluation test. Seeded differential queries and optimizer tests check both eager and streaming execution against this reference.

The differential comparison keeps constants and copied terms exact. When `STR`, `STRDT`, `STRLANG`, or `STRLANGDIR` carries a computed number's spelling, another valid spelling of the same value can compare partially while requiring the result datatype, language tag, and base direction to match. Ordering uses the engine's spelling when returned bindings establish the sort key, and reports the order or slice as unchecked when a key depends on an unobserved spelling after verifying preceding constraints. String transformations and expressions that choose rows or aggregate values are evaluated using the reference spelling.

## SPARQL queries and updates

Queries and updates follow the W3C recommendations and selected Apache Jena ARQ extensions.

### Query and update language

| Capability | Coverage |
|---|---|
| SPARQL 1.1 Query and Update | Evaluates BGPs, `OPTIONAL`, `UNION`, `MINUS`, `FILTER`, `BIND`, `VALUES`, subqueries, `GROUP BY`, `ORDER BY`, `DISTINCT`, `LIMIT`, `OFFSET`, `EXISTS`, and all 10 update forms (`INSERT DATA` through `MOVE`). |
| RDF 1.2 and SPARQL 1.2 | Supports triple terms `<<( s p o )>>`, reification `<< >>`, annotations, base-direction literals such as `"x"@en--rtl`, and `TRIPLE`, `SUBJECT`, `PREDICATE`, `OBJECT`, `isTRIPLE`, `LANGDIR`, `hasLANG`, `hasLANGDIR`, and `STRLANGDIR` across all RDF syntaxes. |
| Property paths and value semantics | Executes `p*`, `p+`, and `p?` as breadth-first searches starting from whichever side join inputs bind, with W3C numeric promotion, comparisons, effective boolean values, and `ORDER BY` total order. |
| Built-in and ARQ functions | Provides all SPARQL 1.1 built-ins, XSD casts (derived integers, `anyURI`, Gregorian types), and ARQ `fn:`, `afn:`, and `math:` libraries ([API.md](../API.md#extension-functions-and-aggregates)). |
| Statistical aggregates | Evaluates `MEDIAN`, `MODE`, `STDEV`, `STDEV_SAMP`, `STDEV_POP`, `VARIANCE`, `VAR_SAMP`, and `VAR_POP` with `DISTINCT` via keywords, `agg:`/`afn:` IRIs, or `AGG <iri>(…)`, matching ARQ semantics. |
| Result and graph formats | Serializes solutions as JSON, XML, CSV, TSV, SPARQL Results Thrift, and `x-sparkles+json` (with executed plan), and graphs as Turtle, N-Triples, N-Quads, TriG, JSON-LD, RDF/XML, TriX, RDF Thrift, RDF Protobuf, and RDF/JSON. |

The ARQ function libraries include `fn:round-half-to-even`, `fn:format-number`, `fn:apply`, duration accessors, timezone adjustment, `fn:normalize-unicode`, `afn:sprintf`, `afn:sha1sum`, and ARQ arithmetic on dates, times, and durations.

Pure single-variable `BIND` expressions can reuse evaluated results across cursor batches inside a query-owned, budgeted cache while preserving RDF term identity and expression errors. Admission uses observed repetition within and across batches, bounded snapshot statistics, and measured evaluation cost when running on more than one worker, leaving rarely repeating inputs rowwise. Volatile expressions and application callbacks always run per row (roadmap [item 293](../ROADMAP.md)). Expressions that can construct a geometry remain outside the cache because constructed geometries stay charged until query end, and roadmap [item 1321](../ROADMAP.md) tracks a releasable charge to admit them. Retrying a single unfinished miss that both performed a large transient allocation and interned an intermediate term before refusing can exceed a tight budget that rowwise evaluation fits (roadmap [item 1322](../ROADMAP.md)).

The embedded web UI pairs a syntax-aware SPARQL editor with per-phase execution timings and table, graph, facet, and plan views ([Query page](../visualization/README.md#query-page)).

![The SPARQL query editor with a grouped SELECT query, per-phase execution timings and tabular results](../images/query.png)

### Aggregate errors

SPARQL allows multiple answers when an argument to `MIN`, `MAX`, `AVG`, or `GROUP_CONCAT` evaluates to an error, such as an unbound variable from `OPTIONAL`. Every query runs under one of three modes, with `jena` as the default across all interfaces.

| Mode | `MIN(?v)` and `MAX(?v)` with unbound `?v` | `AVG` when every argument is an error | `GROUP_CONCAT` over an IRI or number |
|---|---|---|---|
| `jena` | Unbound, matching Apache Jena ARQ. | Unbound. | Uses the lexical form. |
| `sparkles` | Bound values decide the result. | Unbound. | Uses the lexical form. |
| `spec` | `MIN` is unbound while bound values decide `MAX`. | Returns `0`. | Unbound. |

The `jena` mode matches ARQ on unbound values, type errors, all-error groups, and empty groups, including making `GROUP_CONCAT(DISTINCT …)` over zero rows unbound rather than `""`. The `sparkles` mode skips unbound inputs in `MIN` and `MAX`. The `spec` mode follows the literal SPARQL 1.1 and 1.2 algebra, where `ORDER BY` places errors before values, `AVG` divides `SUM` by a count that ignores errors, and `GROUP_CONCAT` requires string inputs. Under all three modes, an error makes `SUM`, `AVG`, and `GROUP_CONCAT` unbound, while `COUNT` and `SAMPLE` ignore errors.

```sparql
SELECT ?person (MAX(?age) AS ?oldest)
WHERE { ?person :child ?c . OPTIONAL { ?c :age ?age } }
GROUP BY ?person
```

For a parent with one child whose age is unknown, `?oldest` is unbound under `jena`, while `sparkles` and `spec` return the greatest known age (`MIN(?age)` is unbound under `spec` as well). Obtaining the bound maximum regardless of mode requires either selecting `sparkles` or computing the aggregate in a subquery outside `OPTIONAL` and joining that subquery optionally.

| Surface | Mode selector |
|---|---|
| HTTP request | Query parameter `aggregate-errors` |
| CLI | `sparkles query --aggregate-errors` or `sparkles serve --aggregate-errors` |
| Dataset default | `/$/aggregate-errors/{ds}` or Fuseki `urn:x-sparkles:symbol#aggregateErrors` |
| Rust and bindings | Rust `QueryOptions::aggregate_errors`, Python `aggregate_errors`, Node.js `aggregateErrors`, JVM `Sparkles.AGGREGATE_ERRORS` and `sparkles:aggregateErrors`, MCP `aggregateErrors` |

When omitted per request, queries inherit the dataset setting at `/$/aggregate-errors/{ds}`, which falls back to `sparkles serve --aggregate-errors`. Materialized views and live queries follow the dataset setting and recompute when it changes. A query specifying a different mode bypasses a view's maintained state and notes that bypass in its plan ([API.md](../API.md#aggregate-errors)).

Internal engine queries that aggregate over optional fields explicitly select `sparkles` so their behavior stays independent of dataset settings. This applies to MCP memory queries, GraphRAG reifier selection, the web UI memory-agent list, and the nearby-features panel.

### Jena ARQ extensions

ARQ syntax extensions are enabled by default and verified against Apache Jena 6.2.0.

| Extension | Capabilities |
|---|---|
| Syntax extensions | Supports `LATERAL` (running as a join when substitution preserves semantics), `p{n,m}` distinct-walk ranges, `CONSTRUCT` with `GRAPH` quad templates, `LET`, `SEMIJOIN`, `ANTIJOIN`, `distinct(…)`, `multi(…)`, and `:p^:q` ([API.md](../API.md#arq-syntax-extensions), [G06](../specs/G06-arq-query-extensions.md)). |
| Composite datatypes | Implements `cdt:List` and `cdt:Map` following Jena 5 and 6, with literal equality and ordering, all 16 `cdt:` functions, `FOLD`, `UNFOLD`, and shared blank-node resolution within the enclosing file or query. |
| Property functions | Implements `list:member`, `list:index`, `list:length`, `apf:container`, `apf:bag`, `apf:seq`, `apf:alt`, `rdfs:member`, `apf:strSplit`, `apf:concat`, `apf:str`, `apf:splitIRI`, `apf:assign`, `apf:bnode`, and `apf:versionARQ` ([API.md](../API.md#arqs-property-functions)). |
| Configurable `DESCRIBE` | Supports default W3C concise bounded descriptions per graph (extended with annotating reifiers), `scbd` (adding incoming triples), and `outgoing` (direct outgoing triples only), with linked-IRI labels and triple or depth caps ([API.md](../API.md#describe)). |

Property functions read variables bound by preceding patterns, and `rdfs:member` acts as an ordinary triple pattern when no container exists in the store. Dataset `DESCRIBE` defaults are configured at `/$/describe/{ds}` or with `sparkles describe-settings` and can be overridden per request. Streamed `DESCRIBE` emits triples per input batch as solutions arrive while keeping seen resources, triples, and nodes within the query memory budget and emitting linked-IRI labels last. When `maxTriples` truncates a streamed description, retained triples can differ from eager execution because resources arrive in batch order.

### Federated queries

`SERVICE` and `SERVICE SILENT` run through the server outbound network policy ([USAGE.md](../USAGE.md#outbound-requests-service-and-load)). By default, `sparkles serve` permits only public network destinations, whereas local `sparkles query` and `sparkles update` commands may also contact private addresses. The policy enforces host allowlists, DNS pinning, validated redirects, request timeouts, and response size ceilings.

Jena's service enhancer options work on `SERVICE` clauses ([API.md](../API.md#service-options-loop-bulk-and-cache), [G10](../specs/G10-service-enhancer.md)).

| Option or target | Behavior |
|---|---|
| `loop:` | Invokes the remote endpoint once per incoming solution. |
| `bulk+n:` | Batches `n` solutions per remote request and retries single solutions if the endpoint truncates a batch response. |
| `cache:` | Stores per-solution results in a budgeted, caller-partitioned per-dataset cache supporting `cache+clear`, `cache+off`, slice reuse (`LIMIT`/`OFFSET`), `--service-cache-ttl` expiry, and disk persistence across restarts. |
| `parallel+n:` | Keeps up to `n` requests of a loop in flight at once, capped by `--service-parallel-max`. |
| `se:cacheLs` and `se:cacheRm` | Lists the caller's cache entries or removes entries for dataset administrators when `--service-cache-mgmt` is enabled. |
| `urn:x-arq:self` | Queries the local dataset itself. |

```sparql
SELECT ?item ?label
WHERE {
  ?item a :Product .
  SERVICE <loop:bulk+50:cache:https://catalog.example/sparql> {
    ?item rdfs:label ?label .
  }
}
```

### Planning and execution

#### Cost estimation and algebraic rewrites

The planner combines persisted cardinality statistics, selective probing, and algebraic rewrites to prune intermediate rows before execution.

| Technique | Behavior and bounds |
|---|---|
| Strict vocabulary decoding | Eager and streaming operators charge memory for decoding vocabulary values and fail the request on refusal. Optional `FILTER` selectivity samples that cannot fit release working memory and fall back to default estimates. |
| Join cardinality estimation | Bulk loads and compactions record subject and bidirectional node characteristic sets (up to 32,768 sets plus remainder) alongside key probes for small inputs, serving star joins, object joins, chain links, and multi-key joins ([OPTIMIZATIONS.md](../internals/OPTIMIZATIONS.md#further-scan-and-filter-optimizations)). |
| Single-row constant binding | When a bounded snapshot read proves a single-variable triple pattern matches exactly one row, the planner binds that value during planning while preserving projected variables, skipping volatile filters, callbacks, and algebra boundaries. |
| Pushdown into `UNION` and `VALUES` | Pushes small BGPs and `VALUES` tables (up to 10,000 rows per table and 20,000 copied rows) into `UNION` branches, `GRAPH` blocks over `UNION`, and safe `BIND`/`FILTER` layers when cheaper, avoiding large coauthor scans in SP²Bench `q8` and `q12b`. |
| `LIMIT` pushdown | Pushes `LIMIT` without `OFFSET` through projections and `BIND` into input-free `SERVICE` clauses and constant-string full-text searches so `LIMIT` succeeds even above `maxHits`. |
| Equality-linked `OPTIONAL` and `FILTER` joins | Joins disjoint `OPTIONAL` sides or `FILTER`-linked groups on `?a = ?b` instead of forming cross products (reducing SP²Bench `q6` at 10M from 1.6 × 10¹² product rows to 7.4 million candidate pairs), with alternating-side early stop for large `ASK`. |

Datasets built before node characteristic sets were stored keep earlier estimates until the next bulk load or compaction. `UNION` and `VALUES` pushdown is skipped when a `FILTER` or `BIND` reads potentially unbound or `UNDEF` values, calls volatile or custom functions (`RAND`, `UUID`, `STRUUID`, `BNODE`), binds `?g` in `GRAPH ?g`, or when the `UNION` contains `SERVICE`, `LATERAL`, or property functions.

`EXISTS` and `NOT EXISTS` in `FILTER` conjuncts, `BIND`, `OPTIONAL` conditions, compound expressions (`IF`, `OR`), aggregate arguments, or `ORDER BY` keys can execute from a per-query key set when cheaper than per-key probing. Rows binding variables read by an inner `FILTER` over a potentially unbound inner pattern fall back to per-row evaluation, and probing precedes short-circuit expression evaluation so rows not reaching `EXISTS` in an `IF` or `OR` are still probed. Automatic execution streams plans containing `EXISTS` in filters, `BIND`, aggregates, or `ORDER BY` at any supported nesting depth without nested `SERVICE`, and streams eligible single-key merge `OPTIONAL` conditions holding `EXISTS` when `merge_left_join` and `merge_pair_conditions` are enabled, keeping non-mergeable, multi-key, switch-disabled, or observable conditional `OPTIONAL` clauses eager.

Index joins can use a bound second variable to skip incompatible rows within an already-read key range without changing order or duplicate semantics. Order comparisons such as `FILTER(?x < ?y)` between two columns of base-vocabulary simple literals for batches of at least 4,096 rows compare vocabulary ids and floor values without decoding strings. Floor lookups use the stored shared prefix length inside each block. A query-scoped shared floor table validates an initial sample left to right before reserving memory, sizes initial capacity from a stratified sample of the first eligible mask within the vocabulary clamp, cache cap, and remaining memory budget, and copies live entries directly into the replacement table on growth so lookups probe only the current table. The cache uses at most 64 MiB or one-sixteenth of the query memory budget, and roadmap [item 1088](../ROADMAP.md) tracks lookup cost on rarely repeating strings.

Property path closure walks charge their visited set, frontier, and edge relations to the query memory budget and check deadlines continuously. Two-unbound-end paths stream start nodes in batches and stop early under `ASK` or `LIMIT`. Predicate and inverse alternatives such as `(ex:p|^ex:q)*` walk by index lookups from any bound end and materialize their edge relation within budget and timeout when both ends are unbound.

#### Eager execution, streaming cursors, and early-stop queries

Queries compile to one plan shape regardless of execution mode ([X05](../specs/X05-streaming-query-execution.md)). Automatic execution, the default across HTTP, CLI, Node.js, and the JVM, streams scans estimated at 1,000 rows or more, groupings estimated at 20,000 input rows or more, plans expected to exceed half the query memory budget when spill is enabled, and every `ASK` without initial bindings. Smaller plans run eagerly. Pass `execution=eager` or `execution=streaming` to override automatic selection.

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

| Mechanism | Execution behavior |
|---|---|
| Early-stop `ASK` and unordered `LIMIT` | Pulls cursor batches in every mode and stops once enough rows arrive. Single scans, `spk:hasPredicate`, and `VALUES` read directly, while small plans (at most 4,096 rows per operator, no `FILTER`/`BIND`/keyed join condition, no produced-row budget) run eagerly when cheaper. |
| Shared join and grouping kernels | Eager and cursor modes share hash, keyed, and merge join kernels and grouping. Standard and ARQ variance/standard-deviation aggregates (including `DISTINCT`) run `[incremental]`, whereas `FOLD`, `MEDIAN`, `MODE`, and custom aggregates sort by group key. |
| Conditional merge `OPTIONAL` | With `merge_pair_conditions` enabled (default), eligible single-key merge `OPTIONAL` cursors evaluate conditions over right-batch pairs before copying output rows, cutting streamed runtime by 6% to 26% for up to one output batch plus pair scratch memory. |
| Range top-k | Ranks parts of an index range without value order in waves of one block-sized morsel per worker, feeding each wave into a bounded heap in index order before the next wave starts. |
| Block-cache scans and charged buffers | Cursor scans track cached index blocks without charging them, and root scans can emit zero-copy batches (roadmap [item 1051](../ROADMAP.md)). Cursor `DISTINCT` uses charged buffers ([X19](../specs/X19-charged-buffers/README.md)). |

Under `ASK` or unordered `LIMIT`, a pure `UNION` runs its cheapest branch first, keyed joins read both sides incrementally, and side-effect-free `FILTER`s ramp input batch size by 4× up to 8 batches (disable with the `grow_input` switch). A `LIMIT` above an inner hash join still builds one full hash side first (about 7 MB for 65,537 rows, roadmap [item 947](../ROADMAP.md)), and pulled small `LIMIT`s over medium joins can cost slightly more than eager evaluation due to memory-ledger locking (roadmap [item 952](../ROADMAP.md)). Conditional merge `OPTIONAL` excludes queries with registered callbacks, volatile or timezone-sensitive expressions, `SERVICE`, or unknown functions inside `EXISTS`. Root zero-copy scans keep decoded columns charged until close, and two-column streamed `DISTINCT` pays 0.8% to 3.3% overhead (roadmap [item 1237](../ROADMAP.md)).

Under `execution=streaming`, `SERVICE path:search` without `path:limit` streams through a resumable reader for all four algorithms with constant or variable endpoints, group inputs, and nested edge patterns. The reader charges its search state and any group or edge-pattern input to the memory budget, reports `fullInputBeforeOutput` when consuming a group or nested edge pattern, and emits each discovered path across matching group rows as found. Results preserve the eager multiset, `pathIndex` numbering, and search counters, though row order without `ORDER BY` can vary among group rows sharing an endpoint.

Under `execution=streaming`, non-`SILENT` `SERVICE` streams remote rows as they arrive, while `SILENT SERVICE` buffers answers under the memory budget so endpoint failures become one empty solution while control, policy, and budget errors still propagate. Unbounded constant-query text searches decode hits page by page, and unbounded history queries page whole commits while pinning retention until the cursor closes. GeoSPARQL scans, joins, relations, and nearest-neighbour queries run natively, vector `ORDER BY` queries fall back to streaming scans when fewer than `k` rows have scores, and leaf ARQ property functions stream collections, containers, `rdfs:member`, and `apf:strSplit` tokens under budget. Input-driven extension operators run batch by batch across input rows, while bounded searches, constant graph algorithms, and count joins materialize once within budget. Strict streaming refuses only late-head non-`SILENT` `SERVICE` responses (roadmap [item 1125](../ROADMAP.md)), user-registered property functions without `prefix_output`, and legacy `ViewSource` implementations without versioned streaming.

Rust, Python, and Node.js expose snapshot-owning `SELECT` and graph cursors, and the JVM pulls `SELECT` batches. All result formats use shared columnar writers across eager and cursor paths (including streamed SPARQL Results Thrift) and cancel on client disconnect. On HTTP, pool-routed cursors open and serialize in one blocking task, eligible automatic cursors drain in place up to 1 MiB before handing off the cursor and buffered prefix to a streaming task, and explicit `execution=streaming` stays on the blocking pool for early first-batch commit and disconnect cancellation. Each active streamed HTTP response uses a bounded 16-entry channel (up to 64 KiB per post-switch chunk, trading up to 768 KiB of queued bytes per stream to avoid producer stalls). Standard `SELECT` responses up to 65,536 rows validate each complete decoded row under query memory credit before writing, preserving exact row counts on budget refusal ([X14 accounting outcome](../specs/X14-unified-executor/SPEC.md#outcome)). Rust callers using `sparql::results::write_with_completion` can run a post-write completion check such as `LimitedWriter::check_completion` without extra I/O, noting that cursor streams and Jena graph and Thrift formats flush the underlying writer before the callback runs.

In the web UI, the Facets tab summarizes returned bindings interactively and writes brushed ranges or selected terms back into the query as triple patterns and `FILTER` clauses ([Facets and Use in query](../USAGE.md#facets-and-use-in-query)).

![The query page Facets tab counting values of ?person across solutions, with a brush on join years that writes the corresponding triple pattern and FILTER into the editor](../images/query-facets.png)

#### Disk spill

Disk spill allows large queries to finish within their memory budget ([X08](../specs/X08-disk-spill-and-server-memory.md)). `sparkles serve` enables spill by default, `--spill off` disables it, and `--spill encrypted` seals every spill frame with AES-256-GCM under a per-file in-memory key. Embedded stores enable spill by setting a directory on `QueryOptions::spill`. Spill files are versioned, CRC-checked, unnamed while open, and deleted when the query or process ends.

```sh
sparkles serve --spill encrypted --query-spill-mb 512 --spill-max-mb 4096
```

| Operator or path | Spilling behavior |
|---|---|
| Full sorts (`ORDER BY`) | Writes sorted runs to disk and merges them within memory bounds. |
| `GROUP BY` and `DISTINCT` | Spills overflow rows into hash-partitioned passes, though a single group's own state (such as a large `DISTINCT` set or `GROUP_CONCAT` string) must fit the memory budget. |
| Hash and merge joins | Hash joins whose build side exceeds its share partition both inputs up to three levels deep and fall back to block nested loops for heavy keys. Merge joins spool long equal-key runs. |
| Eager fallback and caps | Over-budget eager joins, `OPTIONAL`, `MINUS`, and `[incremental]` groupings fall back to spilling cursors, and auto mode retries over-budget eager queries unless they call `SERVICE`. |

`DISTINCT` over partially ordered input holds one leading-column run at a time, and `DISTINCT` over `ORDER BY` pushes below the sort when spill is enabled. Cap per-query spill with `--query-spill-mb` or `spill-mb=` and server-wide spill with `--spill-max-mb`. A spilling hash grouping charges `SUM` and `AVG` subtotals as they grow. When a subtotal cannot grow within the pass's memory share, the grouping writes the remaining arguments for that subtotal to disk and folds them in order before emitting the result.

With explicit `--spill on` or `--spill encrypted`, the server refuses to start if the spill directory is unusable, sits on `tmpfs` or `ramfs`, or is world-writable. With the default setting, the server logs a warning and runs without spill.

### Explaining queries

Every plan node carries an id and a path from the root with identical shapes across estimated, eager, and streamed plans ([USAGE.md](../USAGE.md#explaining-a-query), [API.md](../API.md#explaining-a-query)). The Rust estimator applies initial bindings from `QueryOptions` before planning scans and joins. Nodes report skipped execution, `LIMIT` stops, re-execution counts, pushed-down scan filters, and cache hits. A query stopped by a budget or timeout includes its partial plan in the `application/x-sparkles+json` error body.

`POST /{ds}/sparql/explain` inspects an estimated plan, a read-only run, or a client-supplied plan without calling a language model. Its notes identify the slowest operator, cardinality misestimates, join blowups, late filters, large sorts, open property paths, skipped nodes, and budget pressure, plus a summary of what the query asks. When an `explain` model role is configured, the server can rewrite those notes into prose and verify the result against the plan. The MCP `explain_query` tool accepts `profile`, `notes`, and `useServerModel` (requiring the `serverModels` grant).

```sh
curl -sS -X POST http://localhost:3030/org/sparql/explain \
  -H 'Content-Type: application/sparql-query' \
  --data 'SELECT ?s ?o WHERE { ?s :memberOf ?o }'
```

Finite streamed query, Graph Store, diff, and change responses enforce a 60-second idle timeout (`--stream-idle-timeout`), which ticks only while ready output goes unread, and an optional total transfer ceiling (`--stream-transfer-timeout`). Expiry aborts the transfer and requests query cancellation. If the response-size budget halts output after the first bytes are sent, the server flushes buffered bytes before aborting and records only the rows handed to the transport in access logs and metrics.

![The Pattern tab of a query that ran with Plan on pattern, each edge labelled with its estimated and actual rows, ex:memberOf marked as a misestimate, numbered join badges on the variables and the plan tree beside it](../images/plan-pattern.png)

### Incremental views and live queries

Incremental views and live queries keep query results current after commits ([API.md](../API.md#incremental-views), [F13](../specs/F13-incremental-views-and-provenance.md)).

```mermaid
flowchart LR
    commit["Commit Net Changes"] --> filter["Affected Pattern Filter"]
    filter -->|"unrelated commit"| skip["Skip View Pass"]
    filter -->|"matching predicates"| circuit["Z-Set and Path Fixpoint Circuit"]
    circuit --> state["Versioned Table or Ordered Window"]
    state -->|"checkpoint and recovery"| log["Change Log and View State"]
    state --> read["SERVICE view:read"]
    state --> sse["GET /{ds}/live SSE Diffs"]
```

| Feature | Capabilities and resource bounds |
|---|---|
| Maintained table views and SSE live queries | Compiles `SELECT` or `CONSTRUCT` into a Z-set operator circuit covering BGPs, `GRAPH`, `FILTER`, `BIND`, `UNION`, `OPTIONAL`, `MINUS`, `EXISTS`, `VALUES`, `DISTINCT`, subqueries, `GROUP BY`, `HAVING`, and supported property paths, falling back to `recompute` for unsupported operators. |
| View access and auditing | Allows reads when grants cover every quad, match the view principal's grants, or name `view:{name}` for declassification. Refusals return `403 view-access` and audit uncached, declassified, and refused reads. |
| Streamed view reads | `SERVICE view:read` streams current and stale table versions and rewinds within retained history. Paused readers keep their version charged to the view pool, and versions sharing a local term key share its charge. |
| Maintained property paths | Runs `+` and `*` over IRIs, inverses, sequences, and alternatives in a fixed-point operator (~40 bytes per reachable pair, `VIEW_STATE` format 2), revisiting only walks touching changed edges and handling cycles on deletion ([measurements](../benchmarks/writes/RESULTS.md#property-path-views)). |
| Ordered windows | Maintains the top `k + m + max(k, 100)` rows for `SELECT` queries with `ORDER BY` and `LIMIT k OFFSET m`, refilling only when front deletions exhaust the reserve and preserving tie order across checkpoints ([measurements](../benchmarks/writes/RESULTS.md#ordered-windows-in-views)). |
| Internal circuits and provenance | `Dataset::attach_internal` maintains hidden circuits checkpointed under `circuits/` with optional `count`, `lineage`, or `why` annotations tracked via compaction-safe 128-bit `FactKey` values ([measurements](../benchmarks/writes/RESULTS.md#provenance-annotations)). |

In maintained table views, `MIN`, `MAX`, `GROUP_CONCAT`, and `SAMPLE` store per-group values in an ordered multiset (16 bytes per distinct value), so `GROUP_CONCAT` follows `ORDER BY` order and `SAMPLE` retains a value while it remains present. Commits touching none of a view's patterns skip the view. Identical queries under identical caller access share one circuit, and view state checkpoints and recovers from the change log. On datasets with RDFS on read or materialized inferences in the default graph, views automatically switch to whole-query `recompute` evaluation on relevant commits and switch back when inference turns off. Views and live streams are exposed through `GET /{ds}/live` (with `Last-Event-ID` resume), `Dataset::views`, `Dataset::live`, `sparkles views`, `sparkles query --live`, and Python `Dataset.views` and `Dataset.live`.

Each view circuit accounts for its operator state and scratch space under the view local limit and configured query pool. Access decisions cache up to 1,024 entries per caller and view, and audit records omit graph names. Dropping the circuit returns its credit, while a published version still held by a reader keeps its own credit until that reader drops it. If a `SERVICE view:read` reader needs to rerun the view query, the child uses the request budgets and controls from permission mask preparation through execution, and a strict cursor can rerun the view when the child plan supports strict execution. Reads across a dataset inference or aggregate-error mode change honor their deadline and cancellation without holding the view registry lock across unrelated passes, observe the selected current modes, and apply catalog operation deadlines to catalog waits ([F13 mode-change contract](../specs/F13-incremental-views-and-provenance.md#view-read-deadlines-across-mode-changes)).

Each live query memory limit also bounds its decoded event queue. When the queue would exceed the limit, the next read requests a fresh reset. If the circuit cannot admit initial snapshot decoding, the request fails with `over-budget`. A subscriber joining a shared circuit can open a stream even if the decoded snapshot exceeds its queue limit, in which case the first read requests a reset. If a later diff or reset exceeds its budget, the stream ends with `over-budget`. Unread rows hold server pool credit until delivery, overflow, or close.

Zero-length `*` rows in maintained property paths follow active graph nodes without extra state, while paths with `?`, negated property sets, nested closures, or closures inside sequences remain `recompute` nodes. In ordered windows, order expressions remain maintained as hidden variables even when unprojected, live queries emit each row with its `position`, and `view:read` returns the window in order.

Internal circuits have no HTTP routes, view listings, or `view:read` access. `InternalSpec::with_provenance` and `annotated_rows()` annotate rows with `count` (derivation multiplicity), `lineage` (all contributing quads and negative conditions), or `why` (minimal witness quad sets bounded by `maxWitnesses`, default 8), keeping deletions exact via signed counts. Rows exceeding the witness bound are marked truncated until extra derivations disappear or the circuit rebuilds, and `recompute` nodes and `CONSTRUCT` blank nodes always report truncated unknown witnesses. While incremental passes add little time, `lineage` can expand state size up to 80× and `why` up to 8×, and initial builds take seconds on large joins. Named views and `view:witness`/`view:why` remain planned (roadmap [item 429](../ROADMAP.md)).

## Command line

The single `sparkles` binary ships the server, TDB2-style database commands, and Jena-compatible file tools ([G05](../specs/G05-command-line-tools.md), [USAGE.md](../USAGE.md#file-tools)).

| Command group | Subcommands and behavior |
|---|---|
| Database commands | Runs local database operations (`load`, `query`, `update`, `patch`, `dump`, `compact`, `clone`, `stats`, `log`, `check`, `diff`, `snapshot`, `backup`, `infer`, `shacl`, `shex`, `schema`, and index tools). |
| File and protocol tools | Provides `convert` (`riot`) for streaming RDF conversion, `qparse` and `uparse` for plans, `compare` (`rdfdiff`) for RDFC-1.0 isomorphism, `rsparql` and `rupdate` for remote endpoints, `rset`, and `rdfpatch`. |
| IRI and language-tag checks | Runs `iri` and `langtag` to inspect components, normal forms, canonical case, and scheme warnings. The same checks run under `convert --check`, `load --check`, and `/$/validate/iri`, with `--strict` promoting warnings to errors. |
| Completions and man pages | Generates shell completions for bash, zsh, fish, elvish, and PowerShell via `sparkles completions` and manual pages for every subcommand via `sparkles man` ([USAGE.md](../USAGE.md#shell-completions-and-man-pages)). |

The full local database subcommand set covers `load`, `query`, `update`, `patch`, `dump`, `compact`, `compaction`, `clone`, `stats`, `log`, `check`, `diff`, `snapshot`, `backup`, `repo`, `infer`, `shacl`, `shex`, `validation`, `schema`, `queries`, `graphql`, `text-index`, `vector`, `geo-index`, `quota`, `describe-settings`, and `vocab-index`. Of these, `load`, `query`, `update`, `patch`, `vector`, `compaction`, `quota`, and `describe-settings` also target a remote server with `--server`. `convert` validates, counts, and converts RDF with exact error positions, and `qparse` and `uparse` format queries and updates and print SSE algebra or physical plans.

Target selection for `sparkles update` prioritizes `--loc DIR` over `SPARKLES_SERVER`, while `--server URL --dataset NAME` selects a remote write. When both `--loc` and `--server` are absent, `SPARKLES_SERVER` supplies the URL and `--dataset` remains required, with saved logins supplying credentials. Combining `--loc` with `--server`, `--dataset`, or `--insecure-http` exits with usage status 2. For remote updates, a qualified dataset such as `ds@review` and a non-main `--branch` must agree, whereas an explicit `--branch main` leaves the dataset name as supplied.

Running `sparkles update --loc DIR --dry-run` executes the update against an existing local database and rolls back proposed changes, optionally listing changed quads and emitting a JSON report ([Previewing a write](../USAGE.md#previewing-a-write)).

```sh
sparkles query --loc ./data/org 'SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }'
sparkles update --loc ./data/org --dry-run 'DELETE WHERE { ?s :deprecated true }'
sparkles qparse --plan 'SELECT ?s WHERE { ?s a :Person }'
```

## Formatter and editor support

The formatter, linter, and language server share one engine across the CLI, HTTP API, web UI, and text editors.

| Tool | Scope and entry points |
|---|---|
| Formatter (`sparkles-fmt`) | Formats SPARQL queries and updates, Turtle, TriG, N-Triples, N-Quads, JSON-LD, and SHACL Compact Syntax via `sparkles fmt` and `POST /$/format` (cargo feature `fmt`, on by default; [USAGE.md](../USAGE.md#formatting), [API.md](../API.md#formatting)). |
| Linter (`sparkles lint`) | Runs 19 rules across SPARQL, RDF, JSON-LD, and SHACLC via CLI, `POST /$/lint`, MCP `lint`, and the UI query and shapes editors ([X04](../specs/X04-linter.md), [USAGE.md](../USAGE.md#linting)). |
| Language server and WASM | `sparkles lsp` speaks LSP over stdio with formatting, live syntax and lint diagnostics, prefix completion, and safe quick fixes ([editors.md](../editors.md)). The web UI embeds `sparkles-fmt-wasm` and falls back to `POST /$/format` when absent ([ui/README.md](../../ui/README.md#formatting-in-the-browser)). |

The formatter preserves comments and verifies that every formatted output parses to the identical algebra, dataset, or JSON and is idempotent. Configuration in `.sparklesfmt.toml` controls line width, indentation, prefix grouping and pruning, `a` shorthand, IRI compaction, quote style, operator placement, aligned `VALUES`, directive style, and `turtle-layout = "conventional"` alongside the default diff-friendly layout. The CLI traverses directories respecting ignore files with `--check`, `--write`, `--diff`, and Prettier-style exit codes. Files over `--max-bytes` format statement by statement in bounded memory unless sorting is enabled, and N-Triples and N-Quads also support parallel canonical formatting, external `--sort`, and RDFC-1.0 `--canonicalize`.

The linter checks for undefined or unused prefixes, unused, single-use, or unbound variables, cartesian products, `SELECT *` with grouping, ungrouped variables, `FILTER` scope and equality issues, IRIs with spaces, language tags, redundant or suspicious datatypes, deprecated names, and unused or unmapped JSON-LD terms. Inside Turtle, TriG, and JSON-LD shapes graphs, it checks embedded SPARQL in `sh:select`, `sh:ask`, `sh:construct`, and `sh:update` using `sh:declare` prefixes and SHACL pre-bound variables. Severities are configured in `.sparklesfmt.toml` or via `--rule`, and `--fix` applies verified safe fixes. Editor guides in [editors.md](../editors.md) cover Neovim, Helix, Emacs, and VS Code.

In the web UI, the Pattern pane stays synchronized beside the formatted SPARQL text editor so graph patterns, optional blocks, and filters can be inspected and edited visually ([The Pattern pane](../USAGE.md#the-pattern-pane)).

![The SPARQL query editor beside the Pattern pane showing variable nodes, triple edges, an optional dashed hull, a filter chip, a locked BIND block and result rows](../images/pattern.png)

## Configuration and usage

Exact HTTP parameters and payload schemas live in the API reference, while CLI and workflow guides live in `USAGE.md`.

| Topic | Reference |
|---|---|
| Outbound `SERVICE` and `LOAD` policy | [USAGE.md](../USAGE.md#outbound-requests-service-and-load) |
| Explaining queries and plans | [USAGE.md](../USAGE.md#explaining-a-query), [API.md](../API.md#explaining-a-query) |
| ARQ syntax, functions, aggregates, and property functions | [API.md](../API.md#extension-functions-and-aggregates), [ARQ syntax](../API.md#arq-syntax-extensions), [Property functions](../API.md#arqs-property-functions) |
| `DESCRIBE` modes and aggregate error settings | [DESCRIBE](../API.md#describe), [Aggregate errors](../API.md#aggregate-errors) |
| Incremental views and live queries | [API.md](../API.md#incremental-views) |
| CLI file tools, shell completions, and man pages | [File tools](../USAGE.md#file-tools), [Completions and man pages](../USAGE.md#shell-completions-and-man-pages) |
| Formatting, linting, and editor setup | [Formatting](../USAGE.md#formatting), [Linting](../USAGE.md#linting), [editors.md](../editors.md) |

## Known gaps

Each limit below cites the [central roadmap](../ROADMAP.md) item tracking it.

### SPARQL and formats

Sparkles does not implement ARQ JavaScript functions (`js:`), `afn:context`, Leviathan `lfn:` functions, the `JSON` query form, ARQ's `EXISTS { … }` group element, or multi-argument `AGG`. `afn:print` and `afn:execTime` are no-ops, and `afn:collation` orders by Unicode code point rather than locale (roadmap [item 69](../ROADMAP.md)). `shortest(…)` path syntax is not evaluated, matching ARQ (roadmap [item 51](../ROADMAP.md)). The dataset setting of the `SERVICE` cache has no HTTP route, the cache exposes no Prometheus series, and an in-flight `SERVICE` request ends only when its response arrives or its timeout passes, even after query cancellation (roadmap [items 1349, 1340 and 1341](../ROADMAP.md)).

`xsd:integer`, derived integer types, and `xsd:decimal` literals beyond fixed-width `i64` and `Decimal` ranges evaluate at exact precision up to 4,096 significant digits and 4,096 fractional digits, keeping terminating decimal quotients exact within those bounds. Non-terminating decimal division truncates towards zero to 18 fractional digits on the fixed-width path, while the arbitrary-precision path retains at least 18 fractional digits, or 18 significant digits on sub-10^-18 quotients and up to the dividend's scale, within the same bounds. For `AVG` of integer and decimal inputs, eager queries, cursors, and maintained views follow ARQ by dividing the exact sum by the count, preserving terminating quotients, rounding repeating quotients to 24 fractional digits with half-even rounding, and returning unbound when the average exceeds numeric bounds.

openCypher and JSON query languages are not available (roadmap [items 20 and 72](../ROADMAP.md)).

`sparkles lint` reads files whole and refuses files above `--max-bytes` even in line-oriented formats. It skips embedded SHACL queries in N-Triples, N-Quads, JSON-LD `@index` maps, JSON-LD documents over 8 MiB, ambiguous blank-node holders, or JSON-LD documents whose expansion budget exceeds 4× document size (roadmap [item 444](../ROADMAP.md)).

Mappings do not read PostgreSQL, DuckDB, or object-store Parquet files (roadmap [items 230 and 237](../ROADMAP.md)), and data is imported rather than queried in place as virtual graphs (roadmap [item 43](../ROADMAP.md)). Function maps cover 20 SPARQL functions (roadmap [item 236](../ROADMAP.md)), stored mapping runs are not background tasks and have no web UI page (roadmap [items 233 and 234](../ROADMAP.md)), CLI and upload CSVW checks run strictly only (roadmap [item 450](../ROADMAP.md)), template lookups mint fresh blank nodes for bound dataset blank nodes, and JSON numbers with fractions or exponents lose their source lexical form (roadmap [items 238 and 239](../ROADMAP.md)).

Joins over restricted far-end links, `?x a ?c` objects, and unprofiled large inputs fall back to distinct-value estimates (roadmap [items 454 and 697–699](../ROADMAP.md)). Remaining streaming operator gaps, zero-copy scan block retention, `LIMIT` hash-build costs, and floor-cache overhead are tracked in roadmap [items 947, 952, 1051, 1088, 1125, and 1237](../ROADMAP.md).

Only post-commit `table` views on `main` are available. `graph` views, commit-time maintenance, WebSocket, MCP, Node, JVM, and UI surfaces, per-branch views, and per-fact provenance on named views remain planned, and stored definitions requesting unsupported options (`onFailure: reject`, `declassify: true`) are listed as failed with `unsupported-option` (roadmap [items 17 and 429](../ROADMAP.md)). Ordered windows use a sorted vector whose insertions shift trailing elements at large offsets (roadmap [item 1294](../ROADMAP.md)), emit unknown witnesses under provenance, fall back to `recompute` for unordered `LIMIT`, unlimited `ORDER BY`, and `DISTINCT` over unprojected order keys, and return unordered rows at past commits (roadmap [item 1295](../ROADMAP.md)). Recomputed live windows omit positions, skip `coalesceMs` diff merging, and resume with a `reset` (roadmap [item 1296](../ROADMAP.md)). Named view builds check `memoryBytes` only after a pass and shared circuits inherit their creator's budget (roadmap [item 1298](../ROADMAP.md)). Property path views recompute `?`, negated property sets, nested closures, and closures inside sequences (roadmap [item 544](../ROADMAP.md)), report one witness rather than all (roadmap [item 543](../ROADMAP.md)), walk all step subjects when both ends are unbound (roadmap [item 546](../ROADMAP.md)), and can briefly show a stale zero-length `*` row over the union default graph for graph-restricted readers (roadmap [item 545](../ROADMAP.md)). Backups and persistent clones carry view definitions suspended until resumed, while in-memory clones drop views (roadmap [item 401](../ROADMAP.md)). Views on datasets with RDFS on read or materialized inferences recompute on relevant commits (roadmap [item 221](../ROADMAP.md)), refuse readers whose containment depends on IRI patterns with text between two `*` (roadmap [item 1346](../ROADMAP.md)) or on a protection pattern reading the clock or evaluated under a per-request guard (roadmap [item 1347](../ROADMAP.md)), run single-threaded per dataset with per-dataset live limits (roadmap [items 223 and 224](../ROADMAP.md)), and never read disclosure-guarded graphs (roadmap [item 227](../ROADMAP.md)).

## Roadmap

Core design specifications for this area are [G05](../specs/G05-command-line-tools.md), [G06](../specs/G06-arq-query-extensions.md), [G10](../specs/G10-service-enhancer.md), [X04](../specs/X04-linter.md), [X05](../specs/X05-streaming-query-execution.md), [X08](../specs/X08-disk-spill-and-server-memory.md), [X19](../specs/X19-charged-buffers/README.md), and [F13](../specs/F13-incremental-views-and-provenance.md). Write and view measurements live in [docs/benchmarks/writes/RESULTS.md](../benchmarks/writes/RESULTS.md).

The central [roadmap](../ROADMAP.md) owns priorities and dependencies, and its [completion paths](../ROADMAP.md#completion-paths-for-partially-complete-specs) track the remaining acceptance criteria for items 17, 20, 43, 51, 69, 72, 221–224, 227, 230, 233, 234, 236–239, 293, 401, 429, 444, 450, 454, 543–546, 697–699, 947, 952, 1051, 1088, 1237, 1294, 1295, 1296 and 1298. Open SERVICE work includes items 1125, 1340, 1341, 1349 and 1609. Server-mode stored-query CLI work remains in item 1355.

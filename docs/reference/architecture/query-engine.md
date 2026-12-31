---
description: "Internals of the Sparkles SPARQL query planner and columnar executor: characteristic sets, DPccp join ordering, Leapfrog, StarJoin, batched LATERAL, cursors, and disk spill."
---

# Query planner and executor

Patched `spargebra` parses SPARQL 1.0 to 1.2 (plus Jena ARQ syntax extensions) into
algebra, which `sparkles-core` optimizes using generation statistics, characteristic sets,
sampled filter selectivity, and pruned dynamic programming. Operators exchange 64-bit term
ID columns through either eager evaluation or the unified pull-cursor executor, guarding
every fast path with applicability checks, generic fallbacks, and `EXPLAIN` annotations.
For user-facing SPARQL workflows, see
[SPARQL, protocols, and execution](../../features/sparql-and-execution.md).

![Query execution pipeline from SPARQL AST through cost planner and eager or cursor execution to serialization](../../images/query-execution-pipeline.svg)

## Optimization toggle switches

Every toggleable fast path lives in [`Optimizations`](../../../crates/sparkles-core/src/sparql/ctx.rs)
and can be disabled per query (`QueryOptions::optimizations`) or process-wide via
`SPARKLES_DISABLE_OPTIMIZATIONS=all` or a comma-separated list of names.

| Category | `SPARKLES_DISABLE_OPTIMIZATIONS` names |
|---|---|
| Cardinality and planning | `sampled_filters`, `characteristic_sets`, `set_remainders`, `node_sets`, `key_backoff`, `domain_estimates`, `probed_keys` |
| Filters and scans | `count_filter_runs`, `filter_scan_runs`, `expr_cache`, `range_pushdown`, `point_patterns` |
| Joins and stars | `anti_join`, `keyset_half_count`, `keyset_filter`, `merge_left_join`, `merge_pair_conditions`, `probed_optional`, `keyed_join`, `keyed_left_join`, `batched_join`, `gallop_index_join`, `star_fusion`, `fused_star_costs` |
| Aggregation and top-k | `metadata_counts`, `topk_heap`, `topk_first_key`, `bound_order_keys` |
| Streaming and patterns | `predicate_patterns`, `charset_answers`, `grow_input` |

## Statistics and cardinality estimation

The planner computes exact single-pattern scan cardinalities from block metadata (at most
two block decodes) and estimates join and filter cardinalities from the following sources:

- **Sampled filter selectivity (`sampled_filters`):** replaces the default 30% selectivity
  for single-pattern `FILTER` conjuncts with a snapshot-cached index sample. Sampling checks
  in-memory block min/max keys first at zero I/O, then reads one or two blocks (preferring
  cached blocks, 128 rows each) or full small patterns with delta. At 10.5M triples,
  `foaf:name` `CONTAINS("Ada")` (5% true, 6.5% sampled) drops from 20 ms to 12 ms at
  0.02 to 0.08 ms cached sampling cost.
- **Subject characteristic sets and remainders (`characteristic_sets`, `set_remainders`):**
  bulk load and compaction collect the top 32,768 subject predicate/class signatures
  (admitting up to $2^{20}$ candidates or three-quarters of the collector budget) and fold
  remaining subjects into one remainder record assuming predicate independence. On WatDiv
  1.1M, C3 drops from 1.48 ms to 0.65 ms and C2 from 0.21 ms to 0.03 ms; on WatDiv
  scale-100, remainder accounting trims S3 estimation error within 2x and S5 from 1,041x to
  106x.
- **Bidirectional node characteristic sets (`node_sets`):** captures outgoing predicates,
  incoming predicates, and classes (top 32,768 plus remainder) in one parallel SPO/OPS pass
  using a deterministic count-min sketch when signatures exceed budget. Full builds also
  record sampled characteristic pairs and maximum subject/object degrees (cleared by
  partial compaction until the next full build).
- **Node set accuracy and footprint:** on WatDiv L1 and C2, errors drop from 10 to 87x
  down to 2 to 11x and from 1,222x to 30x; on DBpedia `birthPlace`, from 1,478x to 8x.
  On DBpedia 8.2M, the tradeoff is `stats.json` 5.0 MB to 44.3 MB, open time 0.07 s to
  0.30 s, and RSS 133 MB to 214 MB.
- **Multi-key join backoff (`key_backoff`):** scales multi-key join distinct-tuple divisors
  with exponential backoff (exponents `1`, `1/2`, `1/4`, `1/8`), capped at input size
  (LUBM `q9` estimates 792 for 2,540 rows; `q2` estimates 115 for 28 rows).
- **Constant-restriction domain estimates (`domain_estimates`):** patterns fixing a
  non-`rdf:type` predicate and opposite term divide distinct estimates by the predicate's
  distinct domain size on unchanged snapshots when probes and sets decline.
- **Probed join keys (`probed_keys`):** samples up to 32 keys from `VALUES`, scans, or
  eligible subplans (budgeted at 2 general block reads and 8 single-column interior reads
  per group, skipped on cold ranges) and conditions downstream probes on earlier matches.

## Join ordering and physical join operators

The cost-summary DP / DPccp join orderer searches connected subsets using compact summaries
(cost, estimated rows, sort variable, distinct counts), pruned against a greedy baseline
and unused sort orders. Search is exhaustive up to 10 patterns (WatDiv S1 9-pattern star:
400 ms down to ~1 ms), runs bounded rounds above a ~1 ms budget, and falls back directly to
greedy above 16 inputs or 128 shared variables.

Cost units normalize to scanned rows (1.3 to 2.2 ns/row): hash joins charge 8x the smaller
build input (3 to 15 ns/row) plus 1x the probe input; fallback join distinct-count
estimation applies QLever's 0.7 factor.

- **Leapfrog Triejoin (`join/leapfrog.rs`):** worst-case optimal multi-way join avoiding
  intermediate blowup on cyclic graph patterns (such as triangles and cliques).
- **Fused subject stars (`star_fusion`, `fused_star_costs`):** merges consecutive
  constant-predicate joins on one subject into `StarJoin`, choosing between SPO sweeps and
  per-predicate probes by block cost while costing each arm against the star's input keys.
- **Batched and galloping index joins (`batched_join`, `gallop_index_join`):** probes
  distinct sorted keys directly into index permutations, preserving order and duplicates.
  Galloping cursors skip across block metadata and rows at 35 to 90 ns per clustered key
  and 50 to 630 ns per scattered key (versus 120 to 490 ns and 250 to 1,250 ns for binary
  search), winning over sequential scans (2.2 ns/row) up to ~5% key density.
- **Flat partitioned hash joins:** stores build rows contiguously per key. Inputs of at
  least 64K rows partition into ~8K-row cache-resident chunks built in parallel and probed
  in parallel 32K-row pieces stitched in probe order (1M x 1M join: 62 to 69 ms down to
  16 to 21 ms).
- **Inequality and band joins (`join/inequality.rs`):** numeric order and band filters
  (`FILTER(?x <= ?y && ?y <= ?x + k)`) sort the probe side and scan only the matching
  window instead of forming a quadratic cross product.
- **Symmetric small-demand joins (`RippleJoin`):** for `ASK` or `LIMIT + OFFSET <= 4,096`
  over a non-spilling single-variable inner hash join whose inputs both exceed 4,096
  estimated rows, alternates growing batches from 64 rows while capping the larger side at
  half the smaller estimate and requiring 2x estimated byte headroom.
- **Left, semi, anti, and keyed joins:**
  - `merge_left_join` runs a branch-free zipper merge on sorted single-key `OPTIONAL`
    (10.5M `optional-count`: 15 ms to 6 ms warm).
  - `merge_pair_conditions` evaluates filter conditions on pair chunks before copying rows
    in streamed merge `OPTIONAL`.
  - `probed_optional` probes distinct left keys into a sorted right pattern in eager mode
    (BSBM Explore `q7`/`q8`: 5.2 / 5.8 ms to 3.8 ms).
  - `keyed_left_join` matches disjoint-variable `OPTIONAL` with `FILTER(?a = ?b)` via
    equality keys in 64K-pair chunks (SP²Bench `q6` at 10M triples: $1.58 \times 10^{12}$ product
    rows narrowed to 7.4M pairs).
  - `keyed_join` links FILTER-equality groups and alternates inputs from 64 rows on large
    `ASK`; eager `ASK` over pure `UNION` orders branches by work-to-first-answer.
  - `KeyedSemiJoin` handles deterministic equality joins below a `DISTINCT` that
    reads only one input, as in SP²Bench `q5a`. It streams that input and keeps the
    first accepted match for each row. For a single equality on stored terms whose
    values compare by term identity, the index holds one row number per distinct
    term. Other comparisons use the full SPARQL condition on candidate pairs.
    The outer `DISTINCT` still removes repeats from the streamed input.
  - `anti_join`, `keyset_filter`, and `keyset_half_count` build compact key-only sets for
    single-variable `MINUS`, semi-joins, and anti-joins, counting `COUNT(*)` half-joins
    without materializing rows (10.5M `exists-join`: 128M / 122M instructions to ~82M).
- **Batched `LATERAL`, `EXISTS` decorrelation, and demand-driven paths:**
  - Eligible `FILTER [NOT] EXISTS` decorrelates into a distinct outer-key set probe.
  - Complex `LATERAL` (such as per-key top-k) and correlated `EXISTS` batch outer bindings
    into inner probes (`lateral_batch.rs`), while simple `LATERAL` decorrelates via
    `lateral::join_equivalent`.
  - Demand-driven compound paths such as `(:p/:q)+` follow index ranges from either bound
    end, storing visited `(node, instruction)` state per start so short cursor pulls stop
    mid-step. Simple `p*` and `p+` batch large BFS frontiers into one merged index pass,
    and fused reachability counts promote visited hash sets to a 1-bit-per-term
    base-vocabulary bitmap (up to $2^{31}$ terms) without increasing peak memory.

## Scan, filter, aggregate, and wire fast paths

### SPARQL scan, filter, and wire paths

- **Vocabulary-key and columnar filters:** `CONTAINS`, `STRSTARTS`, `STRENDS`, `REGEX`,
  constant `STRLEN`, and `LANGMATCHES` evaluate directly on stored key bytes in parallel
  without term allocation. Mandatory-literal prefiltering (`keyfilter.rs`) extracts literal
  runs of at least 3 bytes to skip FSST blocks before decompression. Homogeneous columnar
  filter kernels (`colfilter.rs`) evaluate inline integer, boolean, and double expressions
  in chunks without `Value` boxing.
- **Run-based scans (`count_filter_runs`, `filter_scan_runs`):** evaluates single-variable
  filters once per distinct ID run in parallel 8,192-row pieces (10.5M `foaf:name` count:
  14 ms to ~4 ms) and filters runs directly on sorted scans.
- **Range pushdown and point patterns (`range_pushdown`, `point_patterns`):** fixed-prefix
  anchored `STRSTARTS`/`REGEX` restricts base scans to exact ID ranges (DBpedia `"^The B"`
  labels: 18.8 ms to 3.8 ms warm, 1,040 ms to 90 ms cold). Numeric range filters
  binary-search inline integer and single-scale decimal segments (`IndexRangeScan`),
  `range_pushdown` decides non-scan numeric and calendar comparisons on raw IDs (BSBM BI
  `q3`: 41.4 ms to 31.5 ms), and `point_patterns` substitutes unique constant matches when
  estimated rows are at most 4.
- **Expression caching (`expr_cache`):** caches pure single-variable `FILTER`, `BIND`,
  `ORDER BY`, and aggregate evaluations per distinct ID. Cursor `BIND` retains a
  cross-batch map up to 65,536 entries (~6 MiB, or 16,384 for dense inline integers),
  using sketch-based admission and cooldown split control under multi-worker load. On
  tables of at least 1,024 rows, ID-decidable conjuncts run first as tight column loops.
- **Predicate patterns and class sets (`predicate_patterns`, `charset_answers`):**
  `patterns.bin` answers `GROUP BY ?p`, `SELECT DISTINCT ?p`, and `spk:hasPredicate` via
  `PatternCount`/`PatternScan`. For exact `?s a <C>` inputs without deltas, masks,
  reasoning, or remainders, `charset_answers` sums characteristic sets directly (10.5M
  `class-predicates`: ~15 ms to < 0.05 ms).
- **Aggregation and top-k:**
  - `CountDistinctFromIndex`, `CountDistinctFromMetadata`, `GroupCountFromMetadata`, and
    `CountJoinFromRuns` count directly from index metadata or sorted key runs.
  - Incremental `GROUP BY` maintains running `COUNT`, `SUM` (inline exact 64-bit integer),
    `AVG`, `MIN`, `MAX`, and `SAMPLE` per ID key. Grouped `BIND` with `COUNT(*)` evaluates
    once per distinct input ID (up to 16,384 values, $\le 75\%$ distinctness).
  - `ORDER BY ... LIMIT k` uses a bounded top-k heap (`topk_heap`), first-key screening
    (`topk_first_key`), `BIND` key reuse (`bound_order_keys`), ordered-scan early stop
    (`IndexTopK` when reading $\le 50\%$ of rows), and deferred `SUM`/`AVG` evaluation in
    1,024-row batches for only the kept `k` groups.
- **Set-oriented `GRAPH`, `IN`, and federation:** eligible `GRAPH ?g` runs set-oriented
  over quad indexes, and large constant `IN (...)` lists probe hashed ID sets in $O(1)$.
  Federated `SERVICE` pushes bound outer rows as remote `VALUES` clauses and supports
  `loop:`, `bulk:`, and `cache:` enhancers.
- **Pipelined wire rendering (`grow_input`, `rendered.rs`):** result writers pull up to 8
  cursor batches ahead (`grow_input` doubles filter batches 32,768 to 262,144 and top-k
  batches to 65,536) and pre-render TSV, CSV, JSON, or XML rows in parallel with a
  bounded `SELECT` serialization cache (cutting 10.5M HTTP wall time to 0.35x on
  `export-500k` and 0.47x on `optional-chain`).

### Spatial and full-text query paths

Clean WGS 84 nearest-neighbor queries rank candidates directly from R-tree metadata without
decoding geometry payloads (`geo/knn.rs`). Geometry Format `v3` (`column.spkg`) stores
precomputed area and envelope metrics; polygons with at least 16 vertices use dual-tree
Hilbert R-tree joins with per-worker `PreparedCache`, while simpler geometries use direct
single-tree probes. Full-text indexing constructs Tantivy documents in parallel over
bounded admission-controlled queues.

## Unified cursor executor, disk spill, and budgets

### Execution modes and budgets

| Mode | Execution behavior | Memory and spill behavior |
|---|---|---|
| `auto` (default) | Runs through the unified pull-cursor executor (including queries with initial bindings), buffering up to 1 MiB before committing HTTP headers so early failures return proper error status codes. | Charges operator state to `sparkles-budget`; pipeline barriers (hash builds, `DISTINCT`, aggregates, sorts, `DESCRIBE`) hold bounded state. |
| `streaming` | Commits HTTP headers immediately and streams from the first cursor batch. | Pulls bounded batches with explicit budgeted materialization barriers and HTTP backpressure. |
| Disk spill (`--spill on\|encrypted\|off`) | Enabled by default on `sparkles serve` (`encrypted` uses ephemeral in-memory keys). | Spills oversized sorts, groups, `DISTINCT`, hash joins, and merge joins to `--spill-dir` (`--query-spill-mb`, `--spill-max-mb`). |

`sparkles-budget` enforces per-query memory limits (`--query-memory-mb`), the shared server
admission pool (`--total-query-memory-mb` with `--query-admission-wait`), row ceilings
(`--max-rows`, `--max-rows-produced`), deadlines, and cooperative cancellation across every
operator and buffer. Allocator overhead runs roughly 1.16x to 1.2x charged bytes.

### Cache isolation boundaries

| Cache | Key and scope | Safety guarantee |
|---|---|---|
| Decoded-block cache | Storage block and frame ID shared across readers. | Stores read-only raw index columns only; never caches query results. |
| Subtree-result cache | Canonical plan, generation, commit, dataset scope, and triple mask; cross-commit reuse via bounded delta walk. | Excludes local terms, volatile functions, and `SERVICE`; invalidates whenever touched quads intersect plan patterns. |
| `SERVICE` cache | Caller identity and remote endpoint IRI. | Isolates remote credentials and access visibility per caller. |

Sources: [`ctx.rs`](../../../crates/sparkles-core/src/sparql/ctx.rs),
[`joinorder.rs`](../../../crates/sparkles-core/src/sparql/joinorder.rs),
[`leapfrog.rs`](../../../crates/sparkles-core/src/sparql/join/leapfrog.rs),
[`inequality.rs`](../../../crates/sparkles-core/src/sparql/join/inequality.rs),
[`factorize.rs`](../../../crates/sparkles-core/src/sparql/factorize.rs),
[`sortkey.rs`](../../../crates/sparkles-core/src/sparql/sortkey.rs),
[`indexjoin.rs`](../../../crates/sparkles-core/src/sparql/indexjoin.rs),
[`exec.rs`](../../../crates/sparkles-core/src/sparql/exec.rs),
[`cursor.rs`](../../../crates/sparkles-core/src/sparql/cursor.rs),
[`cache.rs`](../../../crates/sparkles-core/src/sparql/cache.rs),
[`bound_service.rs`](../../../crates/sparkles-core/src/sparql/bound_service.rs),
[`enhancer.rs`](../../../crates/sparkles-core/src/sparql/enhancer.rs), and
[`sparkles-budget`](../../../crates/sparkles-budget/src/lib.rs).

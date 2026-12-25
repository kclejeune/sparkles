---
description: Operator fast paths, their eligibility rules and cost-model parameters, and the local measurements behind each query optimization.
---

# Query optimization reference

The [architecture guide](../ARCHITECTURE.md#query-execution-and-optimizations) covers the query pipeline. This reference documents planner selection rules, cost parameters, and local measurements; see [benchmarks](../BENCHMARKS.md) for cross-engine methodology.

Toggleable switches live in [`Optimizations`](../../crates/sparkles-core/src/sparql/ctx.rs) and disable per query (`QueryOptions::optimizations`) or per process (`SPARKLES_DISABLE_OPTIMIZATIONS=range_pushdown,…`). Every fast path has an applicability check, a generic fallback, and `EXPLAIN` reporting.

| Category | Toggleable switches (`SPARKLES_DISABLE_OPTIMIZATIONS`) |
|---|---|
| Cardinality & planning | `sampled_filters`, `characteristic_sets`, `set_remainders`, `node_sets`, `key_backoff`, `domain_estimates`, `probed_keys` |
| Filters & scans | `count_filter_runs`, `filter_scan_runs`, `expr_cache`, `range_pushdown`, `point_patterns` |
| Joins & stars | `anti_join`, `keyset_half_count`, `keyset_filter`, `merge_left_join`, `merge_pair_conditions`, `probed_optional`, `keyed_join`, `keyed_left_join`, `batched_join`, `gallop_index_join`, `star_fusion`, `fused_star_costs` |
| Aggregation & top-k | `metadata_counts`, `topk_heap`, `topk_first_key`, `bound_order_keys` |
| Streaming | `predicate_patterns`, `charset_answers`, `grow_input` |

## Optimizations adopted from QLever

Sparkles adapts QLever's columnar storage, cost-based join ordering, and operator caching while preserving exact RDF term identity and MVCC snapshots.

- **Inline term IDs:** Top 4 bits hold a tag and low 60 bits hold payload (`UNDEF = 0` sorts first). Canonical, losslessly representable numbers and booleans store inline; other literals stay in the vocabulary.
- **Sorted vocabulary:** Base-vocabulary IDs follow sorted term keys, turning prefix/range filters into ID ranges (`Vocab::prefix_range`). Delta-vocabulary IDs follow insertion order and are handled separately.
- **Columnar permutation files:** Blocks encode each column independently (delta, zig-zag varint, LZ4). First and last keys stay in RAM for bound-prefix skipping and exact counts in at most two block decodes.
- **Segmented blocks:** Each column splits into 2,048-row LZ4 frames (restarting deltas per frame) indexed in `<perm>.seg`. Point probes, short scans, and edge counts decode only touched frames (16 KiB per column vs 256 KiB); full-block reads decode all frames or reuse cached columns. Size cost at 10.5M triples: +3.3% permutation files, +3.0% generation (300.6 MB → 309.7 MB).
- **Bulk build pipeline:** Parallel chunked parsing builds per-batch vocabularies, merges them in parallel across sampled key ranges, remaps chunks to global IDs, sorts SPO/OSP/PSO into compressed runs, and merges each in parallel. Partner permutations (SOP, OPS, POS) build from shared streams by sorting shared first-column runs. Temporary quads, front-coded LZ4 vocabularies, and delta-coded ID maps stay compressed.
- **Immutable base plus delta:** Updates layer over immutable base indexes with versioned snapshots and caches. Scans binary-search base rows between delta keys and decode full columns only for changed blocks. Parallel block reads copy only requested columns of changed blocks with deltas merged (uncharged to query budget; ranges with > 65,536 delta keys fall back to ordered scan merge).
- **Background rebuilds:** Compaction builds a new generation from a snapshot while writes continue, remapping and replaying concurrent commits into the new WAL so `?at=` history remains readable. `--rebuild-index-strategy automatic:min:max:fraction` adds WAL size, age, and idle triggers while deferring to loads, backups, and retention holds.
- **Columnar execution and DP planning:** Execution is column-major. Dynamic programming retains the cheapest plan per subset and sort order; merge joins run on sorted scans, and hash joins preserve probe-side order. Oversized groups fall back to bounded rounds or greedy planning.
- **Decoded-block and result caches:** A byte-weighted shared cache holds decoded blocks. A subtree result cache keys on canonical plan and snapshot version (excluding local terms and nondeterministic functions; `EXPLAIN` marks `cached`).
- **GROUP BY + COUNT from index runs:** When grouped on a scan's sort column, counts come directly from block runs without materialization.
- **Planner cost model:** Filters push down as soon as variables bind. Scan sizes are exact from metadata (≤ 2 decodes). Joins estimate via characteristic sets or probed keys, else per-predicate distinct counts with QLever's 0.7 factor. Costs measure scanned rows (1.3–2.2 ns/row): hash joins cost 8× smaller input (3–15 ns/row build) plus 1× probe input. Merge joins gallop skewed inputs; `COUNT(*)` over one pattern reads metadata; transitive paths expand from the bound side.
- **Executed-plan feedback:** Queries emit runtime info trees (estimated vs actual rows and operator time) in `qlever-json` style for the UI.

## Further scan and filter optimizations

Sparkles extends the core pipeline with specialized scan, filter, cardinality, aggregation, and join operators. Only entries with a named switch can be disabled.

### Filter and range pushdown

- **`COUNT(DISTINCT ?v)` from index runs:** Single-pattern distinct counts read a `?v`-sorted permutation and count ID runs (`CountDistinctFromIndex`). Unbound `?s ?p ?o` or predicate-only patterns read index statistics (`CountDistinctFromMetadata`, part of `metadata_counts`).
- **Filters on vocabulary keys:** `CONTAINS`, `STRSTARTS`, `STRENDS`, `REGEX` on `?v` or `STR(?v)`, constant `STRLEN` comparisons, and `LANGMATCHES(LANG(?v), …)` test stored key bytes (`"lexical 0xFF @lang`, `<iri`) directly in parallel without per-term allocation (shared `CONTAINS` finder, per-task regex copy, UTF-8 validity and Unicode scalar `STRLEN` checks). Delta terms test delta keys; inline values use general evaluation.
- **Filtered counts from index runs (`count_filter_runs`):** `COUNT(*)`, `COUNT(?x)`, and `COUNT(DISTINCT ?v)` over a single-variable FILTER read a `?v`-sorted permutation in parallel 8,192-row pieces, testing each ID run once (`CountFilterFromRuns`). Union-graph dedup and oversized deltas fall back sequentially. At 10.5M triples, counting `foaf:name` containing `"Ada"` (1.02M names) takes ~4 ms vs 14 ms materialized.
- **Filters on scan runs (`filter_scan_runs`):** A FILTER over a scan sorted on a tested variable evaluates single-variable conjuncts once per distinct value and copies passing rows in parallel (`EXPLAIN`: `[runs of ?v: N values tested on vocabulary keys, M passed]`). Union-graph dedup and oversized deltas use generic scans; streaming uses whole-block morsels only with empty deltas.
- **Key and ID ranges for fixed prefixes:** Anchored `STRSTARTS` or `REGEX` (`^abc`, at most `s` flag, no alternation) restricts base-vocabulary scans and post-join filters to matching ID ranges (literals for `?v`; literals and IRIs for `STR(?v)`), costing scans by exact range row counts while still checking inline and delta terms. On English DBpedia, `?s a dbo:Band ; rdfs:label ?l FILTER(REGEX(?l, "^The B"))` reads 23,812 labels in 3.8 ms warm (90 ms cold) vs 18.8 ms warm (1,040 ms cold).
- **Pure expressions per distinct value (`expr_cache`):** Pure single-variable FILTER, BIND, ORDER BY, or aggregate expressions evaluate once per distinct ID, caching values and errors (`EXPLAIN`: `[expr cache: …]`, `exprCacheHits`, `exprCacheMisses`, `exprCacheSkipped`). Volatile/effectful calls (`RAND`, `UUID`, `STRUUID`, `BNODE`, `EXISTS`, ARQ UUID aliases, `fn:apply`, `afn:eval`, effectful extensions) always run per row; `NOW` and base IRI fix per query. Constant regexes compile once or share the server table with budgeted match caches.

  Sorted columns deduplicate by run; unsorted columns sample and skip caching if < 50% repeat. Cursor BINDs retain a cross-batch ID map (capped at 65,536 entries / ~6 MiB, or 16,384 for dense inline integers). Admission triggers immediately for dense inline integers, or on first-batch repeats when snapshot stats (walking ≤ 64 plan nodes) estimate domain < 80% of rows; otherwise 1-in-8 repeats (single-worker or non-parallel expressions) or 50% repeats (parallel expressions on multiple workers). Later batches use a 1-in-16 sketch plus exact distinct counts; multi-worker parallel expressions admit weak repetition only when measured rates or split contention justify it, sharing a cooldown split controller. Full caches answer hits and deduplicate batch misses without inserting; budget refusals drop the cache and fall back. Identity copies, volatile expressions, callbacks, and geometry constructors never enter this cache.
- **Numeric range scans:** Numeric constant FILTERs on a scan's sort column read only matching ID ranges (`IndexRangeScan`) via binary search over inline integer and single-scale decimal segments. Doubles and vocabulary literals scan and test; booleans, dates, and blank nodes skip. Planner costs use exact range counts.
- **Comparisons decided on IDs (`range_pushdown`):** Single-variable numeric, `xsd:date`, or `xsd:dateTime` comparisons over non-range-scan tables classify IDs first. Numbers reuse numeric segments lazily; inline dates/dateTimes ≥ 3 days from a constant decide across all ±14h timezones; non-comparable inline kinds fail immediately; vocabulary, computed, and near-boundary values fall back (`EXPLAIN`: `[decided on ids: … for N of M rows]`). At 10M triples (with `bound_order_keys`), BSBM BI `q3` drops from 41.4 ms to 31.5 ms.
- **Single-row point patterns (`point_patterns`):** Patterns with one free variable and ≤ 4 estimated rows probe up to 2 rows and substitute a constant if exactly one matches, turning dependent arithmetic FILTERs into constants while preserving identity, graph scope, and multiplicity. Volatile filters, callbacks, externally referenced variables and permutations with cold ranges keep the original pattern.
- **Whole-block scans under graph filters:** When every row in a block matches the graph filter, the slice copies column-wise.

### Cardinality estimation and join ordering

- **Sampled filter selectivity (`sampled_filters`):** Single-pattern FILTER conjuncts replace the default 30% selectivity with a snapshot-cached index sample (`EXPLAIN`: `[selectivity 0.0650 of 187 sampled rows]`). Sampling reads in-memory block first and last keys first with zero I/O. If too few exist, one or two blocks (preferring cached blocks, sorted on another variable when available) yield 128 rows each, and patterns of at most a few thousand rows are read whole with the delta. Multi-pattern conjuncts keep 30%. At 10.5M triples, `foaf:name` `CONTAINS("Ada")` (5% true, 6.5% sampled) drops from 20 ms to 12 ms, adding 0.02–0.08 ms when blocks are cached or 0.3–0.6 ms when decoding a block.
- **Subject characteristic sets (`characteristic_sets`):** Bulk load and compaction rank subject signatures by frequency and keep up to 32,768 with exact predicate and class counts (after Neumann & Moerkotte). The builder admits candidates in SPO order until it reaches 2^20 signatures or three quarters of the collector budget. Constant-predicate subject joins sum matching sets (indexed once per generation, cached per predicate set). On WatDiv 1.1M, C3 drops 1.48 ms → 0.65 ms and C2 drops 0.21 ms → 0.03 ms.
- **Characteristic-set remainders (`set_remainders`):** Subjects outside the top 32,768 sets aggregate into one remainder record assuming predicate independence, removing the old 95%-coverage cutoff. On WatDiv scale-100 (24,037 sets), S3 error drops within 2× and S5 from 1,041× to 106×; on DBpedia 8.2M (64,814 sets), top 32,768 cover 95% of subjects.
- **Bidirectional node characteristic sets (`node_sets`):** Bulk load and compaction collect outgoing predicates, incoming predicates, and classes (top 32,768 + remainder) in one parallel SPO/OPS pass (partial compaction updates affected nodes). A deterministic count-min sketch selects candidates for a second pass above 2^20 signatures, or above 32,768 when the subject pass exhausted its byte allowance. Object variables of constant predicates use node sets. The class in `?x a ?c` needs a measured pair. Constant objects, subqueries and VALUES can use probes. Errors drop on WatDiv L1 (10–87× → 2–11×), C2 (1,222× → 30×), and DBpedia `birthPlace` (1,478× → 8×). Tradeoff on DBpedia 8.2M: `stats.json` 5.0 MB → 44.3 MB, open 0.07 s → 0.30 s, RSS 133 MB → 214 MB ([cardinality results](../benchmarks/engine/RESULTS.md#cardinality-estimates)).
- **Multi-key join backoff (`key_backoff`):** Multi-key joins divide by distinct key tuples with exponential backoff (exponents 1, 1/2, 1/4, 1/8), capped at input row count. LUBM `q9` estimates 792 for 2,540 rows; `q2` estimates 115 for 28 rows.
- **Constant-restriction domain estimates (`domain_estimates`):** Patterns fixing predicate (non-`rdf:type`) and opposite column (e.g., `?v0 age AgeGroup5`) divide distinct-value estimates by at least the predicate's distinct subject/object count on unchanged snapshots when probes and sets decline. Two inputs with the same predicate, fixed term and direction use their own distinct counts. On WatDiv `S4-2`, `artist`/`nationality` merges (122 est vs 21 actual) and probes `age`/`familyName` with 21 keys instead of 704.
- **Characteristic pairs and degree limits (`node_sets`):** On unchanged snapshots the planner uses statistics from the last full build. The builder samples links by both endpoint sets and records maximum subject and object degrees. A partial compaction that changes the sets drops these statistics until the next full build.
- **Probed join keys (`probed_keys`):** The planner samples up to 32 keys from VALUES, scans and eligible subplans. The planner can condition later probes on earlier matches for a fixed subject. Each group allows two general block reads and eight single-column interior reads. A target that needs more blocks spends no reads. Sampling skips snapshots with cold ranges. [X15](../specs/X15-join-algorithms-and-estimation/SPEC.md#join-estimation-and-execution-in-e12) describes the limits.
- **Cost-summary DP join ordering:** Always active. Searches connected subsets using compact summaries (cost, rows, sort variable, distinct counts), pruned by a greedy baseline and unused sort orders. Exhaustive up to 10 patterns (WatDiv S1 9-pattern star: 400 ms → ~1 ms); groups exceeding the ~1 ms budget run bounded rounds; > 16 inputs or > 128 shared variables use greedy directly.

### Aggregation and top-k

- **Top-k heap (`topk_heap`):** `ORDER BY … LIMIT k` maintains a bounded `k`-row heap (shared by streaming), classifying keys once and evaluating trailing keys only for contenders (`EXPLAIN`: `[top-k heap kept N of M rows]`).
- **Numeric and first-key top-k (`topk_first_key`):** When `topk_heap` is off, numeric top-k ranks rounded keys before exact values, and first-key top-k finds the `k`-th threshold on `k1` before evaluating later keys (`EXPLAIN`: `[first-key prefilter kept N rows]`).
- **ORDER BY keys from BIND (`bound_order_keys`):** Reuses an identical BIND/SELECT expression below `ORDER BY` instead of re-evaluating (excludes volatile and non-SPARQL/XSD functions).
- **Ordered-scan top-k (`IndexTopK`):** Single-pattern `ORDER BY ?v LIMIT k` reads a `?v`-sorted permutation from the best end until `k` rows are proven (inline integers, single-scale decimals, same-sign doubles, base IRIs, and ascending base literals with ≤ 256-byte prefix lookup). Descending literals, blank nodes, and delta terms scan whole; NaN, dates, and durations use plain sort. Chosen when reading ≤ 50% of pattern rows.
- **Incremental GROUP BY:** Single-key `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, and `SAMPLE` update running state in an ID-keyed map, keeping `SUM` as exact 64-bit integers while inline.
- **Count joins from key runs (`CountJoinFromRuns`):** `COUNT(*)` over two single-variable sorted scans sums `(key, run length)` products directly. The smaller side stays in block pieces (charged to memory budget; boundary-spanning runs fold into their starting piece) while the larger side streams in parallel without collecting runs.
- **Deferred SUM and AVG under top-k:** `ORDER BY … LIMIT k` over `GROUP BY` defers `SUM`/`AVG` not read by sort keys, then runs a second pass in 1,024-row batches for the kept `k` groups only (`EXPLAIN`: `[SUM and AVG finished for the N of M groups the sort kept]`), avoiding non-terminating decimal `AVG` allocations for dropped groups. Requires ≥ 4 expected groups per kept row and non-spilling grouping.
- **Grouped BIND counted per value:** Single-key `GROUP BY` over a pure single-variable `BIND` with only `COUNT(*)` counts input IDs in parallel and evaluates the expression once per distinct value (`EXPLAIN`: `[groups counted once per distinct BIND input]`), preserving first-appearance order and unbound errors. Falls back above 16,384 distinct values, > 75% distinctness, or budget refusal.
- **Counts from statistics (`GroupCountFromMetadata`, part of `metadata_counts`):** `GROUP BY ?class` over `?s a ?class` and `GROUP BY ?p` over `?s ?p ?o` read generation stats adjusted for deltas and excluded graphs when probe cost beats scan cost (`EXPLAIN`: `[from statistics, corrected for N delta quads]` or `[from statistics, without N quads of graphs not read]`).

### Join operators, paths and star fusion

- **Batched path frontiers:** `p*` and `p+` expand large BFS levels via one merged index pass instead of per-node seeks.
- **Fused reachability counts:** `COUNT(*)`, `COUNT(?x)`, or `COUNT(DISTINCT ?x)` over a constant-end transitive path counts nodes during traversal (`EXPLAIN`: `[reached nodes counted as the walk found them]`). Once the visited hash set reaches the size of a base-vocabulary bitmap (1 bit/term, up to 2^31 terms), base IDs move to the budgeted bitmap and non-base IDs move to a smaller set, freeing the old set without increasing peak memory.
- **Selective column decoding:** Scans decode only referenced columns into the block cache.
- **Decorrelated EXISTS:** Eligible `FILTER [NOT] EXISTS { P }` evaluates `P` once into a distinct outer-key set probed by outer rows when cheaper and within budget (`EXPLAIN`: `[EXISTS decorrelated on ?y: …]`). Unbound keys probe subsets; inner-only FILTER variables fall back to substitution.
- **Anti-join MINUS (`anti_join`):** Single shared always-bound variable removes left rows by merge or ID hash set (`EXPLAIN`: `[anti-join on ?p by merge]`).
- **Key-set half-join counts (`keyset_half_count`):** `COUNT(*)` over unsorted single-variable semi/anti-joins probes a right-side key set without materializing rows (`EXPLAIN`: `[count semi-join on ?a by key set]`; cursor `countedByKey` in 1,024-key chunks). Oversized spillable sets hand 4,096-key chunks to partitioned joins; multi-key half-joins filter probe batches via join index. At 10.5M triples, `exists-join` drops from 128M (eager) / 122M (cursor) to ~82M instructions.
- **Compact key sets for filtering joins (`keyset_filter`):** Single-variable semi, anti and `MINUS` joins that hash build the set of the right keys without the rows of each key, in both executors (`EXPLAIN`: `[anti-join on ?p by compact key set]`). Joins on several shared variables keep the hash index.
- **Filter conjuncts decided by ids (`expr_cache`):** On 1,024 rows or more, conjuncts whose outcome the raw ids give on every row run first as column loops, and the other conjuncts decode only the rows left. They cover inline integers, clean doubles, booleans and calendar values, equality where one column holds IRIs or blank nodes, and equality with a constant string. A column with an exceptional row, such as an unbound value or `NaN`, takes the per-value path.
- **Merge left joins (`merge_left_join`):** Sorted single-key `OPTIONAL` runs a branch-free zipper merge preserving left sort order (`EXPLAIN`: `[merge on ?p]`). At 10.5M triples, `optional-count` drops 15 ms → 6 ms warm.
- **Pair conditions in streamed merge OPTIONAL (`merge_pair_conditions`):** Evaluates conditions on pair chunks before copying output rows; falls back to copy-and-compact for cross-batch/oversized/spooled runs, tight budgets, or observable/volatile functions (`RAND`, `UUID`, `STRUUID`, `BNODE`, `afn:system-timezone`, `afn:nowtz`, `EXISTS` with `SERVICE`/volatile/non-cast IRIs).
- **Probed OPTIONAL (`probed_optional`):** Eager `OPTIONAL` with a sorted right triple pattern probes only distinct left keys when cheaper (`EXPLAIN`: `[probed for the left side's keys: N keys, … rows read]`). At 10M triples, BSBM Explore `q7`/`q8` drop from 5.2 / 5.8 ms to 3.8 ms. Streamed OPTIONALs read the full right side.
- **Keyed inner joins and alternating ASK (`keyed_join`):** FILTER-equality-linked groups run keyed inner joins. Eager `LIMIT` reads larger inputs in growing prefixes; large `ASK` alternates inputs from 64 rows, stopping at the first match (charging both buffers and dropping finished history), and probes triple-pattern indexes when bounds fit budgets.
- **Eager ASK over bounded UNION:** Orders pure `UNION` branches by work-to-first-answer when conservative bounds fit budgets, propagating exact demand through whitelisted pure operators on unchanged snapshots without a finite produced-row cap.
- **Keyed left joins (`keyed_left_join`):** Disjoint-variable `OPTIONAL` with `FILTER(?a = ?b)` matches candidates via equality keys (IDs, case-normalized language strings, datatype categories) in 64K-pair chunks (`EXPLAIN`: `[keyed on ?a = ?b: N candidate pairs]`). On SP²Bench `q6` at 10M triples, narrows 1.58 × 10¹² product rows to 7.4M pairs.
- **Flat hash joins:** Stores build rows contiguously per key. Inputs ≥ 64K rows partition into ~8K-row cache-resident chunks built in parallel; probes run in parallel 32K-row pieces stitched in probe order (`EXPLAIN`: `[flat hash table: N keys in M parts]`). Joining 1M × 1M drops 62–69 ms → 16–21 ms.
- **Batched index joins (`batched_join`, `gallop_index_join`):** Small-key inputs probe matching key ranges in `IndexJoin`, preserving order and duplicates. With `gallop_index_join`, a permutation cursor gallops across block metadata and rows. In local calibration on 1.05M and 10.5M-triple stores (`sparql/costcal_tests.rs`), galloping costs 35–90 ns per clustered key and 50–630 ns per scattered key (versus 120–490 ns and 250–1,250 ns for separate binary searches) against 2.2 ns per sequentially scanned row. The planner models 15 scanned rows per key plus 3.5 per doubling (256 per touched block, 8 per row read), winning up to ~5% key density and capped at 2× scan cost. Bound two-column probes binary-search the secondary column when ordered.
- **Fused stars (`star_fusion`, `fused_star_costs`):** Consecutive constant-predicate joins on one subject fuse into `StarJoin`, choosing SPO sweeps vs per-predicate probes by block cost and costing each member against the star's input keys.

## Cold reads

Read hints, rolling read-ahead, and parallel decoding overlap disk I/O when index and vocabulary files are outside the OS page cache ([X07 design](../specs/X07-cold-sparse-reads.md)).

```mermaid
flowchart TB
    query["Cold query"] --> constants["Prefetch vocabulary groups"]
    constants --> hints["Read hints for small scans"]
    hints --> cached{"Block decoded in cache?"}
    cached -->|"yes"| rows["Rows to the operator"]
    cached -->|"no"| window["Read-ahead window · 1 to 4 MiB"]
    window --> dense{"Join spans over 25% of segments?"}
    dense -->|"yes"| whole["Decode the whole block once"]
    dense -->|"no"| segment["Decode 2,048-row segments"]
    whole --> rows
    segment --> rows
```

- **Batched constant prefetches:** Before planning lookups, `Vocab::prefetch_keys` requests sparse-index groups for up to 4,096 query constants in one pass. A 1,024-entry hash table per vocabulary skips already-prefetched warm keys.
- **Plan-time scan hints:** Scans ≤ 64 blocks issue kernel read hints for needed columns (plus boundary columns at ends) unless the first block is cached. `LIMIT` scans and larger scans rely on rolling read-ahead; `COUNT` hints its two end blocks only if uncached.
- **Per-scan read-ahead window:** Because files map for random access, `ReadAhead` (`index.rs`) starts at ~1 MiB and doubles at half-consumption up to 4 MiB (bridging ≤ 64 KiB gaps, tracking coverage separately from cached blocks, with current-block fallback on eviction and zero work on warm passes). Vocabulary ID-order passes share the 4 MiB target.
- **Small-table term prefetch:** FILTER, BIND, and ORDER BY over 2–4,095 rows prefetch vocabulary and numeric-column pages once per mapping before row-by-row evaluation; larger tables decode in ID order. Result writers prefetch output term blocks.
- **Parallel join decode:** Index joins decode prefetched columns on a lazy block-cache pool (up to 8 threads, capped at 1/8 of cache per request, parallelizing ≥ 32 segments). Scans and non-caching views skip it.
- **Dense-block switching:** In index format 3, an index join hitting an uncached segment looks ahead across its ranges in that block; if they span > 25% of 2,048-row segments, it marks the block dense and decodes it whole once (avoiding re-decoding blocks on joins > 16,384 ranges).
- **Restart prewarm (`serve --prewarm`):** Records cached block columns and resident pages on shutdown and reloads them asynchronously after readiness ([Memory and caches](../USAGE.md#memory-and-caches)).
- **Cursor batch decode-ahead:** Result writers decode upcoming cursor batches on Rayon while writing current batches (after writing batch 1 so time-to-first-row stays low). SPARQL result writers pull up to 8 batches ahead while query/pool headroom holds 2× batch-1 memory (~11 MiB for 16 three-column batches), radix-sorting IDs before decoding and falling back cell-by-cell on budget refusal. On a 20-thread host, a 500K-row streamed TSV export dropped from 58 ms (1 batch) to 26 ms (3) and 18 ms (8).
- **Pre-rendered wire rows (`sparql/results/rendered.rs`):** Rayon tasks lay out full TSV, CSV, JSON, or XML wire rows alongside term decoding so writers copy whole rows (falling back per-cell for blank nodes, delta terms, or budget pressure; eager answers ≥ 4,096 rows chunk this way). On a shared 20-thread host at 10.5M triples, HTTP wall time fell to 0.35× (`export-500k`), 0.47× (`optional-chain`, 300K rows), and 0.75× (`star-join`, 30K rows).
- **Predicate patterns (`predicate_patterns`):** `patterns.bin` maps each subject to its predicate set (default and union graphs) to answer `GROUP BY ?p`, `SELECT DISTINCT ?p`, and `spk:hasPredicate` via `PatternCount`/`PatternScan`. Delta-touched subjects re-read SPO, falling back to permutations above 1 subject per 32 quads (clamped 1,024–1,000,000), or under triple protections, RDFS on read, specific named graphs, or named-table graph views.
- **Class characteristic sets (`charset_answers`):** For exact `?s rdf:type <C>` inputs with no delta, masks, RDFS/query reasoning, or remainder, and matching class statistics, sums matching characteristic sets directly without reading patterns or inputs (skipping classes with < 1 instance per 16 sets or `rdf:type` property functions). At 10.5M triples, `class-predicates` and `class-predicate-list` drop from ~15 ms (300K instances) to < 0.05 ms.
- **Growing filter and top-k inputs (`grow_input`):** Cursor filters double batch demand from 32,768 up to 262,144 rows (capped by `batch_bytes`, default 1 MiB → 65,536 two-column rows); cursor top-k doubles up to 65,536 rows while raising the byte cap. Memory tradeoff over 300K rows: substring filter 6.7 MB → 12.3 MB, top-k 2.5 MB → 24.1 MB. Independently, totally ordered first-key top-k screens remember rejected values per batch (dates/times/durations screen per row).

## Execution, filter and serialization fast paths

These paths accelerate general relational, type-tag, and serialization patterns, falling back to scalar or generic evaluation when preconditions or memory budgets fail.

- **Integer range and band inequality joins (`sparql/inequality.rs`):** Numeric order/band predicates (`FILTER(?x <= ?y && ?y <= ?x + k)`) sort the probe side and scan only the matching window instead of a quadratic cross product.
- **Mandatory-literal vocabulary prefiltering (`sparql/keyfilter.rs`):** Extracts ≥ 3-byte literal runs from `CONTAINS`, `STRSTARTS`, `STRENDS`, and `REGEX` to skip non-matching FSST blocks before decompression. Small uncompressed blocks (≤ 8 KiB) adaptively stop pre-scanning after 16 zero-skip blocks while keeping 64 KiB cancellation polling.
- **Homogeneous columnar filter kernels (`sparql/colfilter.rs`):** Evaluates inline integer, boolean, and double expressions in fixed-size chunks without `Value` boxing, falling back on mixed tags, delta terms, or errors. String-order comparisons (`?x < ?y`) stay on `string_order_mask`.
- **Batched `LATERAL` and correlated `EXISTS` (`sparql/lateral_batch.rs`):** Batches outer bindings into inner probes for complex `LATERAL` (e.g., per-key top-k) and correlated `EXISTS`; simple `LATERAL` decorrelates via `lateral::join_equivalent`.
- **Set-oriented `GRAPH ?g` and hash-set `IN (...)` (`sparql/exec.rs`, `sparql/expr.rs`):** Evaluates eligible `GRAPH ?g` set-oriented over quad indexes and probes large constant `IN (...)` lists in O(1) via hashed ID sets.
- **Federated `SERVICE` bound-join `VALUES` pushdown (`sparql/plan.rs`, `sparql/exec.rs`):** Batches correlated outer bindings into remote `VALUES` clauses instead of per-row HTTP requests.
- **Bounded `SELECT` serialization cache (`sparql/results/cache.rs`):** Caches escaped JSON, XML, TSV, and CSV renderings for inline and snapshot-immutable term IDs in a bounded arena/hash table released under memory pressure.

## Spatial and full-text optimizations

Spatial and full-text operators avoid full payload decoding and bound memory during parallel indexing.

- **Clean WGS 84 zero-decode k-NN (`geo/knn.rs`):** Ranks nearest neighbors from index metadata without decoding geometry payloads when the slot is clean WGS 84 with no dirty deltas and within vertex limits.
- **Precomputed `v3` metrics and complexity-gated spatial joins (`geo/column.rs`, `geo/join.rs`):** Format `v3` stores area and envelope metrics in `column.spkg`. Polygons ≥ 16 vertices use dual-tree Hilbert R-tree traversal with a bounded per-worker `PreparedCache`; simpler geometries use a direct one-tree probe with batched budget accounting. Unindexed fallbacks skip `build_approx` and `EntryMeta`.
- **Bounded parallel full-text indexing (`text.rs`):** Parallelizes Tantivy document construction over bounded queues with pre-materialization byte admission.

## Bulk loading and mapping optimizations

Bulk ingestion parallelizes parsing and interns repeated mapping keys within bounded memory.

- **Bounded parallel compressed N-Triples/N-Quads parsing (`sparkles-io/src/io.rs`):** Reads decompressed line-aligned chunks under an in-flight byte cap and parses on Rayon workers with pooled sinks (falling back inline inside Rayon or single-threaded).
- **Mapping parent-table tuple interning (`sparkles-mapping/src/mapping/exec.rs`):** Interns repeated parent-table tuples in RML/R2RML joins to avoid duplicate term materialization.

## Reasoning and OWL classification fast paths

Reasoners specialize equivalence lookups, cache derived subgoals, and prune trivial OWL clauses.

- **Constant-predicate `owl:sameAs` specialization (`sparkles-reasoner/src/equiv.rs`, `tier/join.rs`):** Routes static `owl:sameAs` patterns directly through the equivalence-class table.
- **Derived-table cache (`sparkles-reasoner/src/tables.rs`):** Retains bounded derived relation tables across demand-reasoning subgoals and requests within a memory budget.
- **Unit-clause and vacuity shortcuts (`sparkles-owl/src/classify/dl_clause.rs`, `dl_norm.rs`):** Bypasses full clause-bucket traversal for unit clauses and prunes vacuous bottom-filler restrictions during normalization.

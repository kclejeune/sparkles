# Per-request instruction counts

- A: /home/kclejeune/lanes/distinct-1237/bin/base, sha256 d8a155ec16743ec6, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: /home/kclejeune/lanes/distinct-1237/bin/tip, sha256 343c15aee3db020d, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host forge, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 8 rounds of A,B,B,A, 5 warm-up and 20 counted requests per query and process, server CPU 2, client CPU 4, RAYON_NUM_THREADS=1, spinners on
- load before 2.16 2.04 1.82 1/683 2872968, after 3.86 3.42 2.59 3/654 2874220

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| class-predicates | auto | 366.7k | 366.7k | 1.0012 | 0.9998-1.0041 | 0.9967-1.0053 | 0.62% | 0.95% | - | 1.006 | 3.50, 3.50 | 0.07% |  |
| class-predicates | streaming | 400.1k | 400.0k | 1.0000 | 0.9995-1.0006 | 0.9969-1.0016 | 0.34% | 0.68% | - | 1.002 | 5.00, 5.00 | 0.06% |  |
| distinct-join | auto | 19.548M | 19.553M | 1.0003 | 1.0002-1.0003 | 1.0001-1.0004 | 0.01% | 0.04% | - | 0.997 | 3.80, 3.80 | 0.00% |  |
| distinct-join | streaming | 19.077M | 19.081M | 1.0002 | 1.0002-1.0003 | 1.0001-1.0003 | 0.03% | 0.02% | - | 0.994 | 6.78, 6.97 | 0.00% |  |
| distinct-obj | auto | 326.6k | 326.5k | 1.0008 | 0.9992-1.0033 | 0.9956-1.0066 | 0.94% | 1.21% | - | 1.003 | 3.50, 3.50 | 0.08% |  |
| distinct-obj | streaming | 358.5k | 358.6k | 1.0003 | 0.9987-1.0074 | 0.9835-1.0154 | 0.34% | 4.75% | - | 1.007 | 3.00, 3.00 | 0.07% |  |
| distinct-one | auto | 288.700M | 288.884M | 1.0006 | 1.0006-1.0007 | 1.0006-1.0007 | 0.00% | 0.01% | - | 0.978 | 26.02, 25.05 | 0.00% |  |
| distinct-one | streaming | 288.774M | 288.955M | 1.0006 | 1.0006-1.0007 | 1.0006-1.0007 | 0.00% | 0.01% | - | 0.970 | 28.00, 26.33 | 0.00% |  |
| distinct-two | auto | 235.383M | 235.377M | 1.0000 | 0.9999-1.0000 | 0.9997-1.0000 | 0.01% | 0.07% | - | 0.974 | 26.62, 26.57 | 0.00% |  |
| distinct-two | streaming | 235.449M | 235.456M | 1.0000 | 1.0000-1.0001 | 1.0000-1.0001 | 0.01% | 0.01% | - | 0.975 | 29.30, 29.02 | 0.00% |  |
| distinct-two-wide | auto | 2.678G | 2.577G | 0.9621 | 0.9619-0.9621 | 0.9619-0.9623 | 0.06% | 0.06% | - | 0.916 | 263.17, 252.23 | 0.00% | FLAG |
| distinct-two-wide | streaming | 2.679G | 2.577G | 0.9621 | 0.9620-0.9621 | 0.9619-0.9621 | 0.01% | 0.05% | - | 0.916 | 258.83, 252.58 | 0.00% | FLAG |
| expr-agg-arg | auto | 26.161M | 26.207M | 1.0018 | 1.0017-1.0018 | 1.0017-1.0019 | 0.03% | 0.03% | - | 1.007 | 3.50, 3.25 | 0.00% |  |
| expr-agg-arg | streaming | 26.192M | 26.239M | 1.0017 | 1.0017-1.0021 | 1.0011-1.0022 | 0.08% | 0.08% | - | 1.002 | 3.45, 4.15 | 0.00% |  |
| expr-bind-group | auto | 4.919M | 4.920M | 1.0001 | 1.0000-1.0002 | 0.9999-1.0002 | 0.04% | 0.03% | - | 1.000 | 3.50, 3.50 | 0.01% |  |
| expr-bind-group | streaming | 4.949M | 4.950M | 1.0001 | 0.9999-1.0004 | 0.9997-1.0004 | 0.11% | 0.10% | - | 1.005 | 3.00, 3.00 | 0.01% |  |
| group-avg | auto | 41.602M | 41.648M | 1.0011 | 1.0011-1.0012 | 1.0010-1.0012 | 0.04% | 0.04% | - | 1.004 | 4.57, 4.75 | 0.00% |  |
| group-avg | streaming | 41.648M | 41.693M | 1.0011 | 1.0010-1.0012 | 1.0010-1.0012 | 0.04% | 0.03% | - | 1.004 | 6.28, 5.40 | 0.00% |  |
| predicate-counts | auto | 416.1k | 416.3k | 1.0002 | 1.0000-1.0010 | 0.9865-1.0012 | 2.87% | 0.30% | - | 1.003 | 3.50, 3.50 | 0.06% |  |
| predicate-counts | streaming | 441.5k | 441.8k | 1.0003 | 0.9997-1.0012 | 0.9991-1.0015 | 0.22% | 0.23% | - | 1.003 | 3.00, 3.00 | 0.06% |  |
| predicate-subjects | auto | 394.9k | 393.7k | 0.9964 | 0.9697-1.0012 | 0.9627-1.0014 | 5.01% | 0.35% | A | 0.978 | 3.52, 3.40 | 0.06% | FLAG |
| predicate-subjects | streaming | 419.7k | 419.7k | 0.9908 | 0.9893-0.9989 | 0.9874-1.0009 | 2.59% | 1.03% | - | 0.979 | 3.08, 3.00 | 0.06% | FLAG |
| subquery-agg | auto | 1.321M | 1.330M | 1.0039 | 1.0030-1.0062 | 1.0018-1.0077 | 0.42% | 0.98% | - | 1.002 | 3.50, 3.65 | 0.02% |  |
| subquery-agg | streaming | 1.352M | 1.352M | 0.9993 | 0.9983-1.0000 | 0.9959-1.0005 | 0.50% | 0.11% | - | 0.985 | 3.00, 3.00 | 0.02% |  |
| types-grouped | auto | 413.5k | 413.7k | 1.0010 | 0.9994-1.0031 | 0.9985-1.0036 | 0.37% | 0.84% | B | 1.008 | 3.50, 3.50 | 0.06% | SPLIT |
| types-grouped | streaming | 442.4k | 442.1k | 0.9998 | 0.9953-1.0012 | 0.9920-1.0108 | 1.46% | 1.91% | - | 1.005 | 3.00, 3.05 | 0.06% |  |

5 of 26 flagged: distinct-two-wide auto, distinct-two-wide streaming, predicate-subjects auto, predicate-subjects streaming, types-grouped auto (split)
verdict: flagged

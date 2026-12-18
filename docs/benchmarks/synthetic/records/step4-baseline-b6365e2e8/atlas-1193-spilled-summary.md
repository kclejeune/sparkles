# Per-request instruction counts

- A: 55cfccef0, sha256 e6be3d0487d44b08, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: b6365e2e8, sha256 f97ad86e7d39f552, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 6 rounds of A,B,B,A, 5 warm-up and 15 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 3.88 2.48 1.08 1/676 3805028, after 3.24 3.18 2.02 4/670 3807095

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| order-by-expr-spill | streaming | 2.979G | 2.973G | 0.9982 | 0.9981-0.9983 | 0.9980-0.9983 | 0.03% | 0.02% | - | 1.016 | 456.83, 469.83 | 0.00% |  |
| order-by-few-keys | streaming | 3.955G | 3.581G | 0.9054 | 0.9053-0.9054 | 0.9053-0.9054 | 0.05% | 0.03% | - | 0.876 | 500.40, 516.40 | 0.00% | FLAG |
| order-by-many-keys | streaming | 2.392G | 1.764G | 0.7372 | 0.7371-0.7373 | 0.7371-0.7374 | 0.08% | 0.04% | - | 0.715 | 394.88, 351.09 | 0.00% | FLAG |

2 of 3 flagged: order-by-few-keys streaming, order-by-many-keys streaming
verdict: flagged

# Per-request instruction counts

- A: 3d6b3da29, sha256 bbac2b2bba5f26fd, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: b6365e2e8, sha256 f97ad86e7d39f552, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 4 rounds of A,B,B,A, 5 warm-up and 20 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 3.64 2.05 0.85 1/686 3976027, after 3.80 2.62 1.20 3/684 3976802

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| distinct-join | auto | 20.882M | 20.883M | 1.0000 | 0.9999-1.0001 | 0.9999-1.0001 | 0.02% | 0.01% | - | 0.994 | 4.47, 4.53 | 0.00% |  |
| distinct-join | streaming | 20.409M | 20.410M | 1.0001 | 1.0000-1.0001 | 1.0000-1.0001 | 0.00% | 0.01% | - | 0.998 | 6.53, 6.68 | 0.00% |  |
| optional-chain | auto | 142.111M | 142.114M | 1.0000 | 0.9998-1.0000 | 0.9998-1.0000 | 0.04% | 0.05% | - | 1.005 | 18.98, 18.85 | 0.00% |  |
| optional-chain | streaming | 142.167M | 142.172M | 1.0000 | 0.9999-1.0001 | 0.9999-1.0001 | 0.04% | 0.04% | - | 1.005 | 23.65, 23.02 | 0.00% |  |
| order-by-full | auto | 607.430M | 607.437M | 1.0000 | 0.9999-1.0000 | 0.9999-1.0000 | 0.03% | 0.03% | - | 1.007 | 91.12, 91.00 | 0.00% |  |
| order-by-full | streaming | 608.057M | 608.070M | 1.0000 | 1.0000-1.0000 | 1.0000-1.0000 | 0.00% | 0.00% | - | 1.006 | 93.70, 93.28 | 0.00% |  |
| star-join | auto | 41.411M | 41.417M | 1.0001 | 1.0000-1.0004 | 1.0000-1.0004 | 0.09% | 0.07% | - | 0.989 | 10.20, 10.98 | 0.00% |  |
| star-join | streaming | 39.623M | 39.623M | 1.0000 | 0.9976-1.0003 | 0.9976-1.0003 | 0.62% | 0.14% | - | 0.966 | 13.10, 13.10 | 0.00% |  |

0 of 8 flagged
verdict: clean

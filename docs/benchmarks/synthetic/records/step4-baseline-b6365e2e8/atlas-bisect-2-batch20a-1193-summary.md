# Per-request instruction counts

- A: b802e9941, sha256 80e126c4bea3abf7, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: 3d6b3da29, sha256 bbac2b2bba5f26fd, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 4 rounds of A,B,B,A, 5 warm-up and 20 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 3.38 1.31 0.47 1/690 3975239, after 3.64 2.05 0.85 4/688 3976021

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| distinct-join | auto | 20.883M | 20.883M | 1.0000 | 0.9999-1.0002 | 0.9999-1.0002 | 0.01% | 0.04% | - | 1.003 | 4.32, 4.35 | 0.00% |  |
| distinct-join | streaming | 20.428M | 20.409M | 0.9991 | 0.9991-1.0000 | 0.9991-1.0000 | 0.10% | 0.02% | - | 0.990 | 7.10, 6.53 | 0.00% |  |
| optional-chain | auto | 142.111M | 142.120M | 1.0001 | 0.9995-1.0003 | 0.9995-1.0003 | 0.05% | 0.09% | - | 1.026 | 18.65, 18.55 | 0.00% |  |
| optional-chain | streaming | 142.150M | 142.198M | 1.0002 | 0.9999-1.0004 | 0.9999-1.0004 | 0.04% | 0.04% | - | 1.033 | 22.90, 23.70 | 0.00% |  |
| order-by-full | auto | 607.640M | 607.570M | 0.9997 | 0.9995-0.9999 | 0.9995-0.9999 | 0.04% | 0.03% | - | 1.017 | 88.03, 90.50 | 0.00% |  |
| order-by-full | streaming | 608.267M | 608.052M | 0.9996 | 0.9996-0.9997 | 0.9996-0.9997 | 0.00% | 0.00% | - | 1.017 | 90.45, 93.62 | 0.00% |  |
| star-join | auto | 41.396M | 41.413M | 1.0003 | 1.0002-1.0004 | 1.0002-1.0004 | 0.02% | 0.05% | - | 1.006 | 9.65, 10.78 | 0.00% |  |
| star-join | streaming | 39.620M | 39.624M | 1.0001 | 0.9998-1.0015 | 0.9998-1.0015 | 0.05% | 0.30% | - | 1.046 | 12.20, 13.15 | 0.00% |  |

0 of 8 flagged
verdict: clean

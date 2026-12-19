# Per-request instruction counts

- A: 55cfccef0, sha256 e6be3d0487d44b08, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: b802e9941, sha256 80e126c4bea3abf7, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 4 rounds of A,B,B,A, 5 warm-up and 20 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 0.16 0.08 0.02 1/688 3974426, after 3.38 1.31 0.47 3/692 3975233

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| distinct-join | auto | 20.838M | 20.883M | 1.0021 | 1.0018-1.0022 | 1.0018-1.0022 | 0.09% | 0.02% | - | 1.011 | 4.55, 4.47 | 0.00% |  |
| distinct-join | streaming | 20.363M | 20.424M | 1.0029 | 1.0027-1.0034 | 1.0027-1.0034 | 0.01% | 0.12% | - | 1.023 | 6.45, 7.15 | 0.00% | FLAG |
| optional-chain | auto | 140.802M | 142.112M | 1.0093 | 1.0092-1.0095 | 1.0092-1.0095 | 0.02% | 0.04% | - | 1.026 | 18.12, 18.62 | 0.00% | FLAG |
| optional-chain | streaming | 140.826M | 142.150M | 1.0094 | 1.0093-1.0096 | 1.0093-1.0096 | 0.04% | 0.04% | - | 1.029 | 21.82, 22.83 | 0.00% | FLAG |
| order-by-full | auto | 594.339M | 607.639M | 1.0223 | 1.0222-1.0225 | 1.0222-1.0225 | 0.04% | 0.07% | - | 1.033 | 88.35, 87.72 | 0.00% | FLAG |
| order-by-full | streaming | 594.963M | 608.273M | 1.0224 | 1.0222-1.0224 | 1.0222-1.0224 | 0.00% | 0.04% | - | 1.034 | 89.43, 91.42 | 0.00% | FLAG |
| star-join | auto | 40.882M | 41.397M | 1.0126 | 1.0125-1.0127 | 1.0125-1.0127 | 0.02% | 0.03% | - | 1.026 | 10.68, 9.68 | 0.00% | FLAG |
| star-join | streaming | 39.107M | 39.621M | 1.0133 | 1.0131-1.0134 | 1.0131-1.0134 | 0.02% | 0.06% | - | 1.018 | 13.12, 12.47 | 0.00% | FLAG |

7 of 8 flagged: distinct-join streaming, optional-chain auto, optional-chain streaming, order-by-full auto, order-by-full streaming, star-join auto, star-join streaming
verdict: flagged

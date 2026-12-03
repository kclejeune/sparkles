# Per-request instruction counts

- A: 5369883f, sha256 6bcb5af76e7710f6, GCC: (GNU) 15.3.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 23.1.0git; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: fbe62c12, sha256 62611e12e4cce79e, GCC: (GNU) 15.3.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 23.1.0git; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 4 rounds of A,B,B,A, 5 warm-up and 50 counted requests per query and process, server CPU 2, client CPU 4, RAYON_NUM_THREADS=1, spinners on
- load before 1.06 2.84 3.32 1/658 1052713, after 1.14 2.82 3.31 3/659 1053036

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| minus | eager | 3.804M | 3.804M | 1.0001 | 1.0000-1.0002 | 1.0000-1.0002 | 0.01% | 0.03% | - | 1.005 | 3.50, 3.50 | 0.00% |  |
| path-plus | eager | 331.4k | 331.7k | 1.0013 | 1.0007-1.0016 | 1.0007-1.0016 | 0.13% | 0.09% | - | 0.997 | 3.50, 3.50 | 0.04% |  |
| types-grouped | eager | 447.6k | 447.7k | 1.0002 | 1.0001-1.0003 | 1.0001-1.0003 | 0.09% | 0.04% | - | 0.999 | 3.50, 3.50 | 0.03% |  |

0 of 3 flagged
verdict: clean

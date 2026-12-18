# Per-request instruction counts

- A: 55cfccef0, sha256 e6be3d0487d44b08, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: b6365e2e8, sha256 f97ad86e7d39f552, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 6 rounds of A,B,B,A, 5 warm-up and 30 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 0.08 0.04 0.00 1/676 3803390, after 3.88 2.48 1.08 5/678 3805023

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| distinct-join | auto | 20.840M | 20.883M | 1.0019 | 1.0018-1.0022 | 1.0017-1.0022 | 0.07% | 0.02% | - | 1.004 | 4.63, 4.43 | 0.00% |  |
| distinct-join | streaming | 20.363M | 20.410M | 1.0023 | 1.0023-1.0027 | 1.0023-1.0029 | 0.01% | 0.06% | - | 1.014 | 6.43, 6.60 | 0.00% | FLAG |
| distinct-obj | auto | 318.3k | 318.3k | 0.9938 | 0.9912-1.0013 | 0.9910-1.0020 | 1.93% | 0.46% | - | 0.960 | 3.47, 3.50 | 0.00% |  |
| distinct-obj | streaming | 350.1k | 348.1k | 0.9934 | 0.9801-1.0028 | 0.9791-1.0049 | 3.91% | 0.47% | - | 0.995 | 3.12, 3.00 | 0.00% | FLAG |
| expr-order-key | auto | 12.516M | 12.506M | 0.9993 | 0.9991-0.9997 | 0.9990-0.9999 | 0.08% | 0.13% | - | 1.043 | 3.78, 3.73 | 0.00% |  |
| expr-order-key | streaming | 12.534M | 12.529M | 0.9995 | 0.9994-0.9997 | 0.9993-0.9997 | 0.04% | 0.03% | - | 0.994 | 3.68, 4.58 | 0.00% |  |
| group-avg | auto | 49.333M | 49.326M | 0.9999 | 0.9999-0.9999 | 0.9998-0.9999 | 0.01% | 0.02% | - | 1.007 | 5.07, 5.08 | 0.00% |  |
| group-avg | streaming | 49.360M | 49.352M | 0.9999 | 0.9998-0.9999 | 0.9997-0.9999 | 0.03% | 0.02% | - | 1.006 | 5.10, 5.05 | 0.00% |  |
| knows-reach | auto | 90.295M | 63.125M | 0.6991 | 0.6990-0.6991 | 0.6990-0.6991 | 0.02% | 0.02% | - | 0.782 | 4.35, 3.28 | 0.00% | FLAG |
| knows-reach | streaming | 90.303M | 63.145M | 0.6993 | 0.6992-0.6993 | 0.6992-0.6993 | 0.02% | 0.03% | - | 0.786 | 4.78, 5.27 | 0.00% | FLAG |
| optional-chain | auto | 140.784M | 142.124M | 1.0095 | 1.0092-1.0096 | 1.0091-1.0097 | 0.04% | 0.07% | - | 1.068 | 18.05, 19.63 | 0.00% | FLAG |
| optional-chain | streaming | 140.832M | 142.170M | 1.0094 | 1.0093-1.0096 | 1.0093-1.0096 | 0.04% | 0.04% | - | 1.064 | 22.13, 22.78 | 0.00% | FLAG |
| order-by-full | auto | 594.332M | 607.510M | 1.0222 | 1.0219-1.0225 | 1.0218-1.0226 | 0.08% | 0.06% | - | 1.060 | 83.48, 86.70 | 0.00% | FLAG |
| order-by-full | streaming | 594.951M | 608.064M | 1.0221 | 1.0219-1.0223 | 1.0218-1.0224 | 0.04% | 0.04% | - | 1.060 | 82.83, 89.48 | 0.00% | FLAG |
| range-topk | auto | 10.947M | 10.954M | 1.0007 | 0.9999-1.0018 | 0.9994-1.0021 | 0.10% | 0.27% | - | 1.033 | 3.63, 4.03 | 0.00% |  |
| range-topk | streaming | 10.961M | 10.965M | 1.0004 | 1.0003-1.0005 | 1.0003-1.0006 | 0.04% | 0.04% | - | 1.004 | 3.40, 3.35 | 0.00% |  |
| star-join | auto | 40.880M | 41.400M | 1.0127 | 1.0120-1.0136 | 1.0115-1.0138 | 0.62% | 0.62% | - | 1.008 | 10.57, 10.28 | 0.00% | FLAG |
| star-join | streaming | 39.101M | 39.620M | 1.0133 | 1.0132-1.0133 | 1.0132-1.0133 | 0.03% | 0.02% | - | 1.021 | 13.02, 13.10 | 0.00% | FLAG |
| two-hop-count | auto | 21.718M | 21.711M | 0.9997 | 0.9995-0.9999 | 0.9995-0.9999 | 0.06% | 0.02% | - | 1.004 | 11.03, 10.27 | 0.00% |  |
| two-hop-count | streaming | 21.741M | 21.751M | 1.0005 | 0.9999-1.0007 | 0.9999-1.0008 | 0.09% | 0.09% | - | 1.024 | 9.92, 10.97 | 0.00% |  |

10 of 20 flagged: distinct-join streaming, distinct-obj streaming, knows-reach auto, knows-reach streaming, optional-chain auto, optional-chain streaming, order-by-full auto, order-by-full streaming, star-join auto, star-join streaming
verdict: flagged

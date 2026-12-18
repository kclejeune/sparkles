# Per-request instruction counts

- A: 55cfccef0, sha256 e6be3d0487d44b08, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- B: a7de39ac7, sha256 fdb5c0ef918ff256, GCC: (GNU) 16.2.0; Linker: LLD 23.1.1 (/checkout/src/llvm-project/llvm 1b9c0d5ff9bbe7634aead059efe6b11a7eeba145); clang version 21.1.8; rustc version 1.99.1 (58cf8f9c3 2026-10-13)
- host atlas, 13th Gen Intel(R) Core(TM) i5-13500, kernel 7.3.3, perf_event_paranoid 2, kernel instructions not available
- 6 rounds of A,B,B,A, 5 warm-up and 30 counted requests per query and process, server CPU 2, client CPU 3, RAYON_NUM_THREADS=1, spinners on
- load before 0.30 0.12 0.18 1/680 3984303, after 3.81 2.35 1.12 4/689 3985778

Flag: the 95% interval of the instruction ratio does not lie within 1 +- 1% below 2M instructions per request or 1 +- 0.25% above. Spread is (max - min) / median of the per-process counts. Bimodal marks a side whose processes split into two groups or spread by more than 5%, which makes the query inconclusive until it is rerun under an explicit mode. A query with fewer than 3 rounds that hold both builds, or with a window that was not fully counted, is incomplete.

| query | mode | A instr/req | B instr/req | B/A | 95% interval | per-round min-max | A spread | B spread | bimodal | cpu-time B/A | ctx-sw/req A, B | idle share | flag |
|---|---|--:|--:|--:|---|---|--:|--:|---|--:|---|--:|---|
| distinct-join | auto | 20.836M | 21.028M | 1.0092 | 1.0090-1.0093 | 1.0089-1.0093 | 0.02% | 0.06% | - | 1.009 | 4.48, 4.75 | 0.01% | FLAG |
| distinct-join | streaming | 20.363M | 20.549M | 1.0091 | 1.0091-1.0092 | 1.0091-1.0093 | 0.01% | 0.04% | - | 1.006 | 6.45, 6.45 | 0.01% | FLAG |
| knows-reach | auto | 90.287M | 63.126M | 0.6992 | 0.6991-0.6992 | 0.6991-0.6993 | 0.01% | 0.03% | - | 0.785 | 3.45, 3.83 | 0.01% | FLAG |
| knows-reach | streaming | 90.315M | 63.143M | 0.6991 | 0.6991-0.6992 | 0.6991-0.6993 | 0.02% | 0.03% | - | 0.785 | 5.27, 4.78 | 0.01% | FLAG |
| optional-chain | auto | 140.809M | 146.203M | 1.0383 | 1.0382-1.0384 | 1.0381-1.0385 | 0.04% | 0.05% | - | 1.041 | 17.30, 19.48 | 0.01% | FLAG |
| optional-chain | streaming | 140.867M | 146.254M | 1.0382 | 1.0382-1.0383 | 1.0381-1.0383 | 0.03% | 0.04% | - | 1.034 | 22.08, 23.57 | 0.01% | FLAG |
| order-by-full | auto | 594.487M | 645.282M | 1.0855 | 1.0853-1.0855 | 1.0853-1.0856 | 0.03% | 0.06% | - | 1.061 | 86.35, 89.83 | 0.01% | FLAG |
| order-by-full | streaming | 594.959M | 645.759M | 1.0854 | 1.0853-1.0854 | 1.0852-1.0854 | 0.00% | 0.03% | - | 1.064 | 88.57, 93.60 | 0.01% | FLAG |
| star-join | auto | 40.881M | 43.239M | 1.0577 | 1.0567-1.0598 | 1.0563-1.0618 | 0.76% | 0.29% | - | 1.044 | 10.62, 9.93 | 0.01% | FLAG |
| star-join | streaming | 39.117M | 41.463M | 1.0600 | 1.0599-1.0604 | 1.0599-1.0607 | 0.03% | 0.13% | - | 1.025 | 13.37, 9.00 | 0.01% | FLAG |

10 of 10 flagged: distinct-join auto, distinct-join streaming, knows-reach auto, knows-reach streaming, optional-chain auto, optional-chain streaming, order-by-full auto, order-by-full streaming, star-join auto, star-join streaming
verdict: flagged

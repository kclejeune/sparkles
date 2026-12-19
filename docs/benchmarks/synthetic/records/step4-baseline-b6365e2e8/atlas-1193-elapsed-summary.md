# Interleaved A/B on atlas

- kernel: 7.3.3
- cpu: 13th Gen Intel(R) Core(TM) i5-13500
- cpus: 20
- memory: 15614 MiB
- smt siblings: 0-1 10-11 12 13 14 15 16 17 18 19 2-3 4-5 6-7 8-9 
- loader: ld.so (GNU libc) stable release version 2.44.
- busy loops: user (while :; do :; done)
- request client: A=curl B=curl 
- steal during the timed part: 0.00%

Validity: valid. Same-binary spread 2.8% over 2 queries of at least 0.3 ms (at most 3%), server-process speed 0.992 to 1.016 of the median (within 5%).

A and B returned the same sorted TSV answers to all 2 queries.

## Server execution time (execMs, ms)

| query | A | B | B/A | change | per-round B/A | A spread | B spread |
|---|--:|--:|--:|--:|---|--:|--:|
| distinct-join | 1.279 | 1.276 | 0.998 | -0.2% | 1.000 0.998 0.995 0.998 | 0.6% | 0.5% |
| order-by-full | 15.928 | 15.710 | 0.986 | -1.4% | 0.954 1.012 0.983 0.996 | 4.2% | 5.0% |
| **geometric mean** | | | 0.992 | -0.8% | | | |

## Client wall time (ms)

| query | A | B | B/A | change | per-round B/A | A spread | B spread |
|---|--:|--:|--:|--:|---|--:|--:|
| distinct-join | 2.904 | 2.901 | 0.999 | -0.1% | 0.995 0.998 1.001 1.001 | 3.7% | 1.1% |
| order-by-full | 49.240 | 49.225 | 1.000 | -0.0% | 0.981 0.998 1.004 1.001 | 2.2% | 1.8% |
| **geometric mean** | | | 0.999 | -0.1% | | | |

The ratios are medians of all timed requests of B over those of A. Per-round B/A uses the requests of one A,B,B,A round. A spread and B spread compare the medians of the same binary in different server processes.

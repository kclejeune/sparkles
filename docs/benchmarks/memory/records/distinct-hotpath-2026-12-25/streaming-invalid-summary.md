# Interleaved A/B on forge

- kernel: 7.3.3
- cpu: 13th Gen Intel(R) Core(TM) i5-13500
- cpus: 20
- memory: 15614 MiB
- smt siblings: 0-1 10-11 12 13 14 15 16 17 18 19 2-3 4-5 6-7 8-9 
- loader: ld.so (GNU libc) stable release version 2.44.
- steal during the timed part: 0.00%

Validity: INVALID: the host was not quiet enough for a timing comparison. Same-binary spread 5.6% over 6 queries of at least 0.3 ms (at most 3%), server-process speed 0.968 to 1.154 of the median (within 5%).

A and B returned the same sorted TSV answers to all 6 queries.

Load: A 0.96 s, B 0.86 s (B/A 0.895). Store size: A 28 MiB, B 28 MiB.

## Server execution time (execMs, ms)

| query | A | B | B/A | change | per-round B/A | A spread | B spread |
|---|--:|--:|--:|--:|---|--:|--:|
| distinct-join | 1.218 | 1.214 | 0.997 | -0.3% | 1.004 1.031 0.994 0.996 0.997 0.998 1.001 0.996 | 3.3% | 6.5% |
| distinct-one | 2.977 | 2.922 | 0.982 | -1.8% | 0.961 0.989 0.970 0.984 0.991 0.983 0.998 0.970 | 4.8% | 3.4% |
| distinct-two | 1.374 | 1.363 | 0.992 | -0.8% | 0.992 0.994 0.989 0.989 0.995 0.995 0.991 0.987 | 1.8% | 1.7% |
| distinct-two-wide | 40.632 | 31.160 | 0.767 | -23.3% | 0.684 0.993 0.748 0.761 0.758 0.762 0.761 0.812 | 35.4% | 161.2% |
| seg-bind | 114.597 | 112.085 | 0.978 | -2.2% | 0.991 0.965 0.961 0.979 0.990 0.976 0.978 0.984 | 2.2% | 2.1% |
| seg-so | 19.369 | 11.569 | 0.597 | -40.3% | 0.596 0.604 0.594 0.601 0.597 0.597 0.589 0.600 | 0.7% | 6.4% |
| **geometric mean** | | | 0.870 | -13.0% | | | |

## Client wall time (curl time_total, ms)

| query | A | B | B/A | change | per-round B/A | A spread | B spread |
|---|--:|--:|--:|--:|---|--:|--:|
| distinct-join | 3.034 | 3.034 | 1.000 | +0.0% | 1.000 1.000 0.999 0.999 1.000 1.000 1.000 1.000 | 0.8% | 4.0% |
| distinct-one | 24.088 | 24.029 | 0.998 | -0.2% | 0.998 0.999 0.998 0.991 0.998 0.993 0.984 0.998 | 3.5% | 5.5% |
| distinct-two | 19.265 | 19.137 | 0.993 | -0.7% | 0.995 0.990 0.996 0.993 0.980 0.995 0.996 0.993 | 3.6% | 0.6% |
| distinct-two-wide | 213.138 | 197.319 | 0.926 | -7.4% | 0.908 0.991 0.922 0.926 0.924 0.929 0.931 0.940 | 6.4% | 32.4% |
| seg-bind | 144.950 | 142.310 | 0.982 | -1.8% | 0.982 0.974 0.980 0.979 0.984 0.977 0.977 0.990 | 2.1% | 1.5% |
| seg-so | 319.046 | 303.345 | 0.951 | -4.9% | 0.950 0.953 0.957 0.948 0.951 0.951 0.949 0.953 | 1.0% | 1.0% |
| **geometric mean** | | | 0.974 | -2.6% | | | |

The ratios are medians of all timed requests of B over those of A. Per-round B/A uses the requests of one A,B,B,A round. A spread and B spread compare the medians of the same binary in different server processes.

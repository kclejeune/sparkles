# Eager-against-cursor matrix

- host: forge
- binary commit: b6365e2e8
- binary sha256: f97ad86e7d39f552e001aade0fd117e7a8ed0988114b1bdc90ac830c40cec2ae
- started: 2026-12-18T03:41:37Z
- ended: 2026-12-18T06:03:51Z
- settings: 31 queries, scales 100000 1000000 people, threads 12 1, 2 rounds of A,B,B,A, 3 warm-up and 10 timed requests per query and server

Every cell's eager and streaming answers agree.

## 1.05m-1t: 1.05M triples, 1 thread

| query | eager ms | streaming ms | streaming / eager | eager exec ms | streaming exec ms |
|---|--:|--:|--:|--:|--:|
| class-predicate-list | 1.228 | 1.977 | 1.610 | 0.003 | 0.004 |
| class-predicates | 1.741 | 1.974 | 1.133 | 0.005 | 0.006 |
| contains | 2.547 | 2.800 | 1.099 | 0.841 | 0.844 |
| count-all | 1.972 | 1.977 | 1.003 | 0.005 | 0.006 |
| distinct-join | 3.140 | 3.038 | 0.968 | 1.483 | 1.274 |
| distinct-obj | 1.969 | 1.946 | 0.989 | 0.004 | 0.005 |
| employee-docs | 1.983 | 1.986 | 1.001 | 0.040 | 0.044 |
| exists-join | 2.795 | 2.808 | 1.005 | 0.768 | 0.770 |
| export-500k | 235.105 | 186.876 | 0.795 | 2.326 | 0.416 |
| expr-agg-arg | 3.378 | 3.907 | 1.157 | 2.089 | 1.933 |
| expr-bind-group | 1.975 | 1.982 | 1.004 | 0.317 | 0.346 |
| expr-order-key | 1.978 | 2.077 | 1.050 | 0.810 | 0.780 |
| group-avg | 3.298 | 4.702 | 1.426 | 2.021 | 3.272 |
| knows-reach | 11.436 | 11.758 | 1.028 | 10.127 | 10.076 |
| lang-filter | 2.800 | 2.800 | 1.000 | 1.364 | 1.354 |
| minus | 1.974 | 1.975 | 1.000 | 0.324 | 0.238 |
| not-exists | 1.976 | 1.975 | 1.000 | 0.211 | 0.258 |
| optional-chain | 15.156 | 14.055 | 0.927 | 2.098 | 2.102 |
| optional-count | 1.975 | 1.974 | 0.999 | 0.377 | 0.141 |
| order-by-full | 50.243 | 50.308 | 1.001 | 16.031 | 16.677 |
| path-plus | 1.935 | 1.975 | 1.021 | 0.010 | 0.011 |
| predicate-counts | 1.899 | 1.983 | 1.044 | 0.005 | 0.006 |
| predicate-subjects | 1.978 | 1.982 | 1.002 | 0.007 | 0.008 |
| range-topk | 1.973 | 1.976 | 1.002 | 0.557 | 0.550 |
| regex-iri | 3.694 | 3.732 | 1.010 | 2.518 | 2.522 |
| star-join | 5.000 | 5.191 | 1.038 | 1.399 | 1.448 |
| star-lookup | 1.985 | 1.988 | 1.002 | 0.067 | 0.070 |
| subquery-agg | 1.973 | 1.972 | 0.999 | 0.170 | 0.170 |
| two-hop-count | 3.948 | 4.002 | 1.014 | 2.704 | 2.714 |
| types-grouped | 1.595 | 1.973 | 1.237 | 0.006 | 0.010 |
| values-star | 1.979 | 1.984 | 1.003 | 0.017 | 0.021 |
| **geometric mean** | | | 1.042 | | |

## 1.05m-12t: 1.05M triples, 12 threads

| query | eager ms | streaming ms | streaming / eager | eager exec ms | streaming exec ms |
|---|--:|--:|--:|--:|--:|
| class-predicate-list | 0.468 | 0.637 | 1.361 | 0.005 | 0.006 |
| class-predicates | 0.465 | 0.647 | 1.390 | 0.007 | 0.008 |
| contains | 1.155 | 1.336 | 1.157 | 0.452 | 0.498 |
| count-all | 0.501 | 0.650 | 1.297 | 0.008 | 0.008 |
| distinct-join | 3.045 | 2.779 | 0.912 | 1.732 | 1.365 |
| distinct-obj | 0.493 | 0.605 | 1.228 | 0.007 | 0.006 |
| employee-docs | 0.728 | 0.813 | 1.116 | 0.055 | 0.053 |
| exists-join | 1.707 | 1.759 | 1.031 | 0.892 | 0.823 |
| export-500k | 225.118 | 118.934 | 0.528 | 2.289 | 0.383 |
| expr-agg-arg | 3.249 | 2.889 | 0.889 | 2.414 | 2.018 |
| expr-bind-group | 1.089 | 1.131 | 1.039 | 0.378 | 0.364 |
| expr-order-key | 1.631 | 1.647 | 1.009 | 0.883 | 0.827 |
| group-avg | 3.193 | 4.312 | 1.350 | 2.349 | 3.390 |
| knows-reach | 11.402 | 11.216 | 0.984 | 10.393 | 10.277 |
| lang-filter | 1.333 | 1.478 | 1.109 | 0.638 | 0.675 |
| minus | 1.245 | 1.020 | 0.820 | 0.504 | 0.254 |
| not-exists | 0.912 | 1.077 | 1.180 | 0.246 | 0.271 |
| optional-chain | 14.373 | 10.096 | 0.702 | 2.325 | 2.142 |
| optional-count | 1.143 | 0.885 | 0.774 | 0.423 | 0.157 |
| order-by-full | 40.040 | 30.529 | 0.762 | 7.517 | 6.100 |
| path-plus | 0.467 | 0.689 | 1.477 | 0.014 | 0.015 |
| predicate-counts | 0.478 | 0.696 | 1.456 | 0.006 | 0.008 |
| predicate-subjects | 0.473 | 0.659 | 1.394 | 0.009 | 0.011 |
| range-topk | 1.450 | 1.487 | 1.025 | 0.648 | 0.571 |
| regex-iri | 1.508 | 1.631 | 1.082 | 0.791 | 0.795 |
| star-join | 5.169 | 4.497 | 0.870 | 1.658 | 1.646 |
| star-lookup | 0.847 | 0.942 | 1.112 | 0.094 | 0.090 |
| subquery-agg | 0.897 | 0.889 | 0.991 | 0.248 | 0.162 |
| two-hop-count | 1.544 | 1.554 | 1.006 | 0.775 | 0.724 |
| types-grouped | 0.546 | 0.621 | 1.137 | 0.009 | 0.013 |
| values-star | 0.692 | 0.790 | 1.141 | 0.023 | 0.024 |
| **geometric mean** | | | 1.049 | | |

## 10.5m-1t: 10.5M triples, 1 thread

| query | eager ms | streaming ms | streaming / eager | eager exec ms | streaming exec ms |
|---|--:|--:|--:|--:|--:|
| class-predicate-list | 1.924 | 1.974 | 1.026 | 0.003 | 0.004 |
| class-predicates | 1.879 | 1.974 | 1.051 | 0.005 | 0.006 |
| contains | 9.119 | 9.177 | 1.006 | 7.893 | 7.903 |
| count-all | 1.418 | 1.975 | 1.393 | 0.007 | 0.007 |
| distinct-join | 21.727 | 19.063 | 0.877 | 16.757 | 13.513 |
| distinct-obj | 1.732 | 1.976 | 1.141 | 0.004 | 0.005 |
| employee-docs | 1.982 | 1.984 | 1.001 | 0.053 | 0.057 |
| exists-join | 7.981 | 8.764 | 1.098 | 6.489 | 6.843 |
| export-500k | 240.978 | 183.033 | 0.760 | 2.454 | 0.425 |
| expr-agg-arg | 22.647 | 23.980 | 1.059 | 21.309 | 22.463 |
| expr-bind-group | 4.011 | 4.330 | 1.080 | 2.844 | 3.018 |
| expr-order-key | 9.576 | 8.784 | 0.917 | 8.225 | 6.879 |
| group-avg | 23.358 | 39.204 | 1.678 | 22.066 | 37.320 |
| knows-reach | 128.675 | 129.976 | 1.010 | 127.316 | 128.149 |
| lang-filter | 14.471 | 14.484 | 1.001 | 13.211 | 13.188 |
| minus | 4.518 | 3.567 | 0.789 | 3.266 | 2.282 |
| not-exists | 3.401 | 3.804 | 1.118 | 2.131 | 2.490 |
| optional-chain | 146.831 | 146.620 | 0.999 | 35.541 | 28.205 |
| optional-count | 5.405 | 2.807 | 0.519 | 4.085 | 1.287 |
| order-by-full | 718.054 | 718.535 | 1.001 | 389.831 | 402.584 |
| path-plus | 1.234 | 1.977 | 1.602 | 0.008 | 0.008 |
| predicate-counts | 1.977 | 1.982 | 1.003 | 0.005 | 0.006 |
| predicate-subjects | 1.526 | 1.982 | 1.299 | 0.007 | 0.008 |
| range-topk | 6.889 | 6.607 | 0.959 | 5.589 | 5.170 |
| regex-iri | 25.653 | 25.595 | 0.998 | 24.400 | 24.313 |
| star-join | 36.515 | 39.243 | 1.075 | 14.275 | 15.426 |
| star-lookup | 1.987 | 1.987 | 1.000 | 0.060 | 0.064 |
| subquery-agg | 2.808 | 2.806 | 0.999 | 1.449 | 1.482 |
| two-hop-count | 28.587 | 28.653 | 1.002 | 27.272 | 27.257 |
| types-grouped | 1.945 | 1.974 | 1.015 | 0.006 | 0.011 |
| values-star | 1.980 | 1.984 | 1.002 | 0.018 | 0.022 |
| **geometric mean** | | | 1.027 | | |

## 10.5m-12t: 10.5M triples, 12 threads

| query | eager ms | streaming ms | streaming / eager | eager exec ms | streaming exec ms |
|---|--:|--:|--:|--:|--:|
| class-predicate-list | 0.480 | 0.627 | 1.306 | 0.005 | 0.006 |
| class-predicates | 0.482 | 0.651 | 1.352 | 0.007 | 0.008 |
| contains | 2.448 | 2.529 | 1.033 | 1.662 | 1.646 |
| count-all | 0.466 | 0.621 | 1.333 | 0.009 | 0.009 |
| distinct-join | 20.929 | 18.549 | 0.886 | 15.434 | 13.761 |
| distinct-obj | 0.485 | 0.591 | 1.217 | 0.006 | 0.004 |
| employee-docs | 0.756 | 0.839 | 1.111 | 0.076 | 0.072 |
| exists-join | 7.272 | 7.966 | 1.095 | 6.237 | 6.941 |
| export-500k | 228.851 | 116.013 | 0.507 | 3.803 | 0.390 |
| expr-agg-arg | 20.845 | 23.440 | 1.124 | 19.621 | 22.415 |
| expr-bind-group | 2.849 | 4.054 | 1.423 | 2.045 | 3.145 |
| expr-order-key | 8.143 | 7.942 | 0.975 | 7.176 | 7.017 |
| group-avg | 22.698 | 38.508 | 1.697 | 21.408 | 37.436 |
| knows-reach | 129.823 | 129.182 | 0.995 | 128.504 | 128.059 |
| lang-filter | 3.248 | 3.364 | 1.036 | 2.466 | 2.468 |
| minus | 4.128 | 3.249 | 0.787 | 3.356 | 2.379 |
| not-exists | 3.023 | 3.524 | 1.166 | 2.224 | 2.588 |
| optional-chain | 161.316 | 117.169 | 0.726 | 51.473 | 40.540 |
| optional-count | 5.046 | 2.183 | 0.433 | 4.169 | 1.338 |
| order-by-full | 519.784 | 410.153 | 0.789 | 200.211 | 194.659 |
| path-plus | 0.514 | 0.659 | 1.281 | 0.013 | 0.011 |
| predicate-counts | 0.494 | 0.675 | 1.366 | 0.006 | 0.007 |
| predicate-subjects | 0.499 | 0.610 | 1.221 | 0.010 | 0.009 |
| range-topk | 3.172 | 3.305 | 1.042 | 2.307 | 2.357 |
| regex-iri | 5.327 | 5.367 | 1.008 | 4.510 | 4.522 |
| star-join | 35.968 | 30.075 | 0.836 | 14.870 | 13.712 |
| star-lookup | 0.867 | 0.879 | 1.014 | 0.083 | 0.075 |
| subquery-agg | 1.463 | 1.383 | 0.945 | 0.735 | 0.604 |
| two-hop-count | 6.121 | 6.349 | 1.037 | 5.213 | 5.442 |
| types-grouped | 0.542 | 0.712 | 1.315 | 0.009 | 0.012 |
| values-star | 0.711 | 0.792 | 1.114 | 0.024 | 0.024 |
| **geometric mean** | | | 1.033 | | |

Times are medians over every timed request of the client's wall time (curl time_total) and of the server's execMs. The ratio is of the wall times.

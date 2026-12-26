# Reading the server's code ahead without mapping it

This record compares the resident memory of a server that maps all of its machine code at
start with one that only reads the code into the page cache. It covers roadmap items 40
and 88.

## Setup

- **Host:** `atlas`, a 13th Gen Intel Core i5-13500 with 15 GiB of RAM and Linux 7.3.3. Other
  builds ran during the measurements, so the variants ran in shuffled order within each
  round. The load average at the start of each run is in the records.
- **Baseline binary:** a release build of `e50990dc8`.
- **Variants:** copies of the baseline that differ in one byte, the advice that
  `prefault_code` passes to `madvise`. `willneed` passes `MADV_WILLNEED`, and `none` passes an
  invalid value. All other code and its placement are identical.
  [binaries.sha256](binaries.sha256) identifies the three files.
- **Data:** 10,527,319 quads from `gen-data.py 1000000`. The result cache was off.

One `MADV_WILLNEED` request over the whole code range reads nothing on this kernel, so both
variants tested a server whose code was in the page cache already. The shipped change
requests 256 KiB windows. [windows.py.txt](windows.py.txt) dropped the binary from the page
cache first and measured 0 MiB read by one request and 196 MiB by the windows, in 46 ms. The
windows took 1.4 ms over cached pages. The binary built from the shipped source has not
run this probe.

## Sixteen readers

Each run starts a fresh server, sends every benchmark query once, waits two seconds, resets
the peak and sends 640 star joins from 16 keep-alive clients. The table gives medians of
five rounds, and [ab.jsonl](ab.jsonl) holds every run.

| Variant | Peak RSS (range) | Peak file-backed | Idle RSS | Queries/s | p50 | p95 |
|---|---:|---:|---:|---:|---:|---:|
| Maps the code | 960 MiB (938 to 1,010) | 270 MiB | 284 MiB | 189.5 | 78.7 ms | 125.1 ms |
| `willneed` | 875 MiB (818 to 886) | 142 MiB | 156 MiB | 193.0 | 77.7 ms | 121.0 ms |
| `none` | 870 MiB (798 to 880) | 146 MiB | 158 MiB | 189.4 | 78.7 ms | 122.1 ms |

The code spans 196 MiB. After its referenced bits were cleared, the query suite and the
16-reader load referenced about 11 MiB of it ([hot.py.txt](hot.py.txt)).
The kernel maps neighbouring cached pages on each fault, so more than that becomes resident:
the file-backed peak fell by 128 MiB, less than the whole of the unused code.

## First request after a start

Each sample is the first request to a fresh server, 28 paired samples per query with the
files in the page cache ([first.json](first.json), [first.py.txt](first.py.txt)).

| Query | Maps the code | `willneed` | Median paired difference (95% interval) |
|---|---:|---:|---:|
| `path-plus` | 1.183 ms | 1.246 ms | +0.079 ms (0.012 to 0.169) |
| `count-all` | 1.045 ms | 1.118 ms | +0.084 ms (0.019 to 0.130) |
| `values-star` | 1.736 ms | 1.864 ms | +0.117 ms (0.013 to 0.227) |

## Purge delay

The `willneed` binary ran the same probe at four values of `MIMALLOC_PURGE_DELAY`, under a
higher load average of about 12. The server failed to start in one run at 100 ms and one at
1000 ms, and the cause was not recorded, so those rows are medians of four
([purge.jsonl](purge.jsonl)).

| Delay | Runs | Peak RSS (range) | Queries/s | p95 | Page faults per query |
|---:|---:|---:|---:|---:|---:|
| 1000 ms | 4 | 913 MiB (831 to 941) | 174.8 | 135.8 ms | 232 |
| 250 ms, the default | 5 | 836 MiB (824 to 905) | 155.3 | 144.7 ms | 429 |
| 100 ms | 4 | 804 MiB (752 to 855) | 165.0 | 143.2 ms | 677 |
| 50 ms | 5 | 785 MiB (711 to 816) | 147.6 | 154.5 ms | 994 |

The peak and the page faults follow the delay. The throughput differences are within the
noise of the shared host, so these runs do not support changing the default.

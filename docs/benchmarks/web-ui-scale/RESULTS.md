# Workbench regression records

The [browser harness](README.md) exercises the editor and Explore on large graphs.
The [run catalog](RUNS.json) identifies the inputs and builds.

## Opening the editor

The [Chromium trace and measurements](runs/2026-11-04-stanley-4ab93ecb-a199a8ae)
cover first render, selection, scrolling and graph expansion. The shared laptop
used software WebGL, so frame times do not predict GPU rendering performance.

## The head of the summary

The [server run](runs/2026-11-21-wally-0779d666-bd3bcea4/README.txt) records
cold and warm requests for ontology metadata. Its timer excludes browser rendering.

## Run environment

| Run | Host | Commit / Build | Record |
|---|---|---|---|
| Web UI at scale (Workbench trees and Explore) | `stanley` (shared laptop, headless Chromium with software WebGL) | Older UI and shared server `4ab93ecb` vs. newer UI `a199a8ae`, 2026-11-04 | [2026-11-04-stanley-4ab93ecb-a199a8ae](runs/2026-11-04-stanley-4ab93ecb-a199a8ae), [RUNS.json](RUNS.json) |
| Ontology summary `?view=head` (item 735) | `wally` (12th Gen Intel Core i7-12800H, 20 threads, 31 GiB RAM) | Pre-item-735 `0779d666` vs. `?view=head` `bd3bcea4`, 2026-11-21 | [2026-11-21-wally-0779d666-bd3bcea4](runs/2026-11-21-wally-0779d666-bd3bcea4/README.txt) |

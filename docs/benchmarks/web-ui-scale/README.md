---
description: Methodology for browser benchmarks of Workbench trees and the Explore graph on large inputs.
---

# Web UI at scale

These Sparkles-only browser benchmarks measure Workbench ontology and thesaurus trees and the Explore graph on large inputs against a release server. They record time to first usable row, API request counts and bytes, scroll frame times through 10,000 rows, JavaScript heap size, and Explore expansion to 1,000, 5,000, and 20,000 nodes; see [Query, explore, and analytics](../../features/ui-query-and-explore.md) for UI rendering thresholds.

The retained runs track Sparkles UI and `?view=head` ontology summary regressions across commits on an Intel Core Ultra X7 358H laptop and a 32 GiB Intel Core i7-12800H workstation instead of ranking external workbenches. Because the headless Chromium runs used software WebGL on a shared laptop, frame times track relative regressions and do not predict hardware-GPU frame rates.

Read the [results](RESULTS.md), a [manual report](../README.md#evidence-and-generated-reports) of the retained run record, and the [run catalog](RUNS.json).

## Measured scope

The harness lives in `ui/tests/perf` and `ui/scripts/perf-*`. A seed script loads datasets once into a persistent directory, starts the release server, and serves the UI build under test so two builds compare against identical data. Playwright drives headless Chromium through three alternating repetitions per build, starting a fresh server per group and recording the one-minute load average.

- **Workbench trees:** opens the ontology editor and waits for the first visible class-tree row, recording last long task (>50 ms), network idle, API routes and bytes (wire and decoded), post-GC JavaScript heap, and row and DOM counts. Reveal cases jump to a deep class and past the first page of a wide level; the scroll case expands a family to 10,038 rows via **Show more** and measures wheel-scroll frame timestamps.
- **Explore graph:** opens a resource in a 90-ary tree and expands nodes until reaching the target node count, recording first graph time, per-expansion latency, drawn and held node counts, long tasks, heap, and 5-second synthetic pan-and-zoom frame times. A separate case opens a hub resource with 20,000 neighbors for the group node.

## Inputs

- **ChEBI lite 256:** real release file matching the [ontology entity search](../entity-search/README.md) benchmark.
- **Synthetic NCBI Taxonomy:** `ui/scripts/perf-gen-taxon.mjs` generates a deterministic depth-40 OBO taxonomy with 10,000- to 100,000-child families, scientific labels, ranks, and 1-in-7 synonyms at 300,000, 1,000,000, and 2,600,000 classes.
- **Explore and thesaurus:** `ui/scripts/perf-gen-hub.mjs` generates the Explore fixtures, and the UNESCO Thesaurus from the design seed supplies the thesaurus case. Run records store every file checksum.

## Limits of these runs

- Headless Chromium renders WebGL in software via SwiftShader, so frame times reflect CPU work rather than a hardware GPU (the older Cytoscape canvas was also CPU-drawn).
- Pan and zoom use synthetic wheel and drag events, and shared-laptop background load (load average 2 to 12) adds timing noise.
- The taxonomy is synthetic, and the largest 2.6M-class size was not opened in the updated build because the server's ontology summary alone holds 4 GB at 1 million classes.

## Running it

```sh
cd ui
SPARKLES_BIN=/path/to/sparkles-release SPARKLES_UI_DIR=/path/to/ui/build \
  node scripts/perf-seed.mjs
PERF_URL=http://127.0.0.1:PORT PERF_OUT=DIR PERF_LABEL=after \
  pnpm exec playwright test --config playwright.perf.config.ts
node scripts/perf-summary.mjs DIR/baseline DIR/after
```

`ui/tests/perf/README.txt` lists case, repetition, and target variables, and `scripts/perf-run.sh` runs two builds alternately on fresh servers. Run on a quiet host with no competing builds or tests.

## Individuals paging

`ui/scripts/perf-individuals.mjs` compares two production UI builds against one server on a synthetic ontology with 50,250 named members of one type, a second asserted type, three untyped members, and an anonymous assertion subject. It verifies group counts, duplicate-free continuation, direct lookup of the final member, incoming-only entity selection, and rendered row counts in the Individuals tab.

The harness separates cold type-bucket discovery on the first root request from warm typed-member and continuation pages, then runs alternating browser trials in fresh contexts against a shared warm terminology mapping. It records first usable type buckets, first displayed individual, API bodies, wire and decoded sizes, and exact source identities (finite reads only, excluding the long-lived change feed). Incomplete trials are saved before rejecting the run; full correctness is reported only for complete runs.

Compared with the earlier capped listing baseline, member pages bound transfer and browser DOM rows, while bucket discovery and Untyped reads still scan their scope and typed member pages scan that type's membership. The existing terminology mapping cost still applies.

Run the server alone on its host with a receipt naming host, compiler, source commit, and binary checksum; published timings require the reference benchmark host. The harness refuses to overwrite an existing record.

```sh
cd ui
INDIVIDUALS_BACKEND=http://127.0.0.1:45200 \
INDIVIDUALS_BEFORE_UI=/path/to/before/ui/build \
INDIVIDUALS_AFTER_UI=/path/to/after/ui/build \
INDIVIDUALS_BEFORE_SOURCE=BASE_COMMIT \
INDIVIDUALS_AFTER_SOURCE=TIP_COMMIT \
INDIVIDUALS_SERVER_RECEIPT=/path/to/server-receipt.json \
INDIVIDUALS_OUT=/path/to/new-run.json node scripts/perf-individuals.mjs
```

A test-only Rust diagnostic counts index rows visited by the individuals module on the same fixture across root discovery, typed pages, direct lookup, and Untyped reads (excluding terminology mapping, bounded name reads, and shared quad existence probes):

```sh
mbx test -p sparkles --features ontology --lib measure_individual_scan_work -- --ignored --nocapture
```

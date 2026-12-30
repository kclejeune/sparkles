---
description: Methodology for OWL 2 EL and DL classification benchmarks measuring taxonomy agreement, coverage, runtime and memory against ELK and peer reasoners.
---

# OWL 2 EL and native DL classification

These benchmarks measure taxonomy agreement, axiom coverage, runtime, and memory on biomedical and standard OWL ontologies: the Gene Ontology (GO), ChEBI lite, the ORE 2015 EL sample (298 ontologies), the ORE 2015 DL splits, and generated differential suites. See the [classification spec](../../specs/F24-owl-classification/SPEC.md#outcome) and [OWL 2 classification](../../features/owl-classification.md) for supported fragments, and [results](RESULTS.md) plus [run catalog](RUNS.json) for evidence.

On the Intel Core i5-13500 reference host, Sparkles classifies GO in 77 ms and ChEBI lite in 393 ms at 8 threads (versus 579 ms and 2,591 ms for ELK), completes all 298 ORE EL ontologies in 70.00 s at 4 threads, and finishes all 591 ORE DL ontologies in 292.37 s at 4 threads (beating Konclude on 552 of 580 common strict files). ELK remains faster on large structural EL removals, and Konclude remains faster on select hard DL ontologies.

## Measured scope

- **In-memory classification (`el_classify`):** parses an annotation-free functional-style file (`.ofn`) first, then times indexing, saturation, and transitive reduction in place without file I/O. Peak RSS includes the parsed axioms. `--el-only` restricts to EL for ELK comparisons, and `--no-coverage` disables Sparkles' incomplete-class coverage pass when comparing against ELK (which has no coverage pass).
- **End-to-end file classification (`sparkles ontology classify`):** times the full process from file read to taxonomy output (`--no-assertions` restricts to TBox).
- **Incremental edits (`incremental_classify`):** compares kept-state edits and restores against fresh classification after checking taxonomy, excluded-axiom, and fallback parity ([incremental DL](RESULTS.md#incremental-native-dl-classification), [incremental EL](RESULTS.md#incremental-classification-against-elk), [assertions](RESULTS.md#kept-classification-with-assertions)).
- **Restart reload (`kept_restart_bench`):** compares cold `classify()`, reopen-and-reuse `classify()` (`reused = true`), and direct sidecar reload without opening the ontology ([restart results](RESULTS.md#kept-classification-reload-after-a-restart)).

## The reference reasoners

`scripts/elk-compare/elk.sh` invokes checksum-pinned Nix packages under memory-capped systemd scopes:

- **ELK 0.6.0 and Whelk 1.2.1:** OWL 2 EL reasoners timed post-parse via `ElkClassify.java` (ELK on OWL API 5.1.20 / JDK 17; Whelk single-threaded on OWL API 4.5.22).
- **HermiT 1.4.5.519 and Konclude 0.7.0-1138:** complete OWL 2 DL reasoners (HermiT single-threaded on OWL API 5.1.20; Konclude Linux x86-64 binary, one process per run via `konclude.py`). Konclude's logged classification time minus parsing still includes writing the class hierarchy.
- **ROBOT 1.9.11:** bundled with ELK 0.6.0, runs end-to-end OBO release pipeline commands (`reason`, `reduce`, `relax`, `materialize`).

## Correctness evidence

- `scripts/el-oracle.py` reduces direct taxonomies into equivalence nodes and direct edges, checking zero missing or extra edges, node mismatches, or unsatisfiable-class differences against ELK, HermiT, Konclude, and GO or ChEBI asserted release hierarchies (`--asserted`).
- `scripts/elk-compare/dl-oracle.py` and `ours-compare.py` judge classification, consistency, and realization against HermiT and Konclude on ORE 2015 DL (deterministic splits via `ore-dl.py scan`) and generated differential corpora (`--strict` requires exact named-individual signatures).
- Property tests in `crates/sparkles-owl/tests/integration/classify.rs` verify EL++ completion and incremental edits against an independent naive implementation.

## Reproducing a run

Each run directory's `run.sh.txt` records the exact commands, heaps, and limits for GO, ChEBI lite, and ORE 2015 (Zenodo record 18578, `ore2015_sample.zip`). Interleaved Sparkles and Konclude DL timing rounds use `scripts/elk-compare/ore-dl-bench.py`, keeping Konclude's taxonomy conversion and HermiT oracle checks outside the timed window.

The upstream Zenodo ORE 2015 archive contains three DL files with RFC 3987-invalid characters inside IRIs: `[` and `]` in `ore_ont_5753.owl`, and `U+FFFD` in `ore_ont_16542.owl` and `ore_ont_9881.owl`. By default, `scripts/elk-compare/ore-dl.py extract` deterministically percent-encodes those characters inside `<...>` IRI tokens while leaving quoted string literals untouched so every compared engine reads the same repaired inputs.

Extraction writes `iri-repairs.json` beside the extracted files with original and repaired SHA-256 digests and per-character replacement counts for each modified ontology. Pass `--no-repair-iris` to extract the raw archive bytes instead.

[Manual results](RESULTS.md) · [Run catalog](RUNS.json) · [Reference setup](../reference/README.md)

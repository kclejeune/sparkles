---
description: Correctness guarantees, W3C conformance suites, dual-executor equivalence, differential testing, WAL fault injection, API contracts, and X20 formal verification.
---

# Correctness and verification

Sparkles validates query semantics, storage durability, reasoning completeness, and API
contracts across six verification layers: W3C conformance harnesses, dual-executor and
spill equivalence matrices, differential testing against reference engines, crash and
fault-injection suites, automated API compatibility checks, and bounded TLA+ formal
verification models.

## Conformance test harnesses

`scripts/fetch-test-suites.sh` fetches pinned sparse checkouts of the external conformance
suites (~50 MB total) for local and CI execution. Suites run in parallel across independent
test states via `mise` tasks.

| Suite | Task or test harness | Verified scope |
|---|---|---|
| W3C SPARQL 1.0, 1.1, 1.2 | `mise run test:w3c` (`crates/sparkles-core/tests/w3c.rs`) | 482 SPARQL 1.0, 328 Query, 157 Update, and 269 SPARQL 1.2 tests. |
| Apache Jena ARQ and CDTs | `crates/sparkles-core/tests/` | 655 composite datatype (CDT) tests and ARQ property-function tests. |
| W3C SHACL and SHACLC | `mise run test:shacl` (`crates/sparkles-shacl/tests/w3c_shacl.rs`) | 98 Core, 20 SPARQL, 8 list, 146 node-expression, and SHACLC syntax tests. |
| ShEx 2.2 | `mise run test:shex` (`crates/sparkles-shex/tests/shextest.rs`) | ShEx syntax suite and 99.9% of ShEx validation tests. |
| W3C CSVW and JSON-LD 1.1 | `mise run test:jsonld`, `crates/sparkles-mapping` | 270 of 270 W3C CSVW tests; W3C JSON-LD 1.1 expansion, compaction, flattening, RDF, and framing manifests. |
| GeoSPARQL 1.1 | `crates/sparkles-geometry` | 37 of 44 Oxigraph GeoSPARQL tests (7 documented exceptions); Jena spatial tests. |
| W3C OWL 2 RL, QL, DL | `crates/sparkles-owl/tests/w3c_owl.rs`, `sparkles-reasoner` | 97 of 102 OWL 2 RL verdicts per mode; OWL 2 QL rewriting and EL/DL classification tests. |
| openCypher TCK and Graphalytics | `mise run test:tck`, `testsuite/graphalytics/` | openCypher TCK read-only subset; all six Graphalytics algorithms on reference example graphs. |

## Dual-executor equivalence, spill matrices, and differential testing

Every W3C SPARQL test executes in both eager collected mode and unified pull-cursor mode
across multiple batch sizes. Setting `SPARKLES_W3C_SPILL=plain` or `encrypted` forces the
entire cursor-mode W3C suite through disk spill paths so spilling sorts, groups, `DISTINCT`,
hash joins, and merge joins match in-memory answers identically. Each toggle in
`Optimizations::NAMES` (`SPARKLES_DISABLE_OPTIMIZATIONS`) allows comparing any specialized
operator directly against its generic fallback.

Differential suites cross-check answers against external reference engines:

- **SPARQL and RDF:** Apache Jena and Oxigraph answer fingerprints across synthetic,
  WatDiv, SP²Bench, BSBM, and DBpedia benchmark queries.
- **OWL 2 and rule reasoning:** HermiT, ELK, Konclude, Nemo, and ROBOT taxonomy and
  materialized closure equivalence checks across ORE, GO, ChEBI, LUBM, and OWL2Bench.
- **Parser and formatter hardening:** patched `spargebra` 0.4.8 runs a recursion-free
  nesting pre-scan before parsing, capping bracket depth at 256 and algebra depth at 1,024
  to prevent stack overflows on untrusted input, and enforces cumulative resolved-IRI byte
  budgets inside `ParserState` (`vendor/spargebra/PATCHED.md`). `sparkles-fmt` tests
  idempotence, semantic preservation across RDF and SPARQL corpora, and dropped-token fault
  detection (`SPARKLES_FMT_FAULT=drop-token`).

## Crash recovery and API contract checks

Storage and backup tests use the `failpoints` Cargo feature to cut WAL buffers, side files,
and lock leases at exact boundaries:

- **WAL and MVCC crash tests (`crates/sparkles-core/tests/wal_mvcc_model_check.rs`):**
  exercise cross-file damage, byte-truncated frames, torn commit markers, lagging catalogs,
  and mid-log corruption refusal.
- **Read-only store audits:** `sparkles check` verifies permutation metadata, vocabulary
  checksums, WAL integrity, and derived-index bindings without acquiring a write lock.
- **API, CLI, and binding compatibility gates:** `docs/api-compatibility.toml` and
  `mise run api:check` verify `http` (OpenAPI 3.1 schema diffs), `cli` (clap command and
  parser trees), `rust-source` (public Rust exports), `binding-source` (P06 parity matrix
  in `crates/sparkles/bindings.toml`), and `cli-json-exit` contracts on every fast CI run.

## Formal verification (X20)

Corpus and conformance tests cannot exhaust every crash point or concurrency interleaving.
The X20 formal verification program pairs bounded TLA+ models with live Rust trace
conformance checks (`mise run test:tla`, `scripts/check-tla.py`,
`scripts/check-tla-traces.py`). Both `everystate` 0.4.13 and TLC 2.19 check every model
and require seeded fault configurations to trigger the exact expected invariant violation
and counterexample so vacuous models cannot pass.

| TLA+ model | State space (everystate and TLC) | Checked invariants | Seeded faults and live Rust trace checks |
|---|---|---|---|
| `formal/CommitRecovery.tla` | 2,825 generated, 1,380 distinct, depth 16 | `Acknowledged`, `IntactPrefix`, `MonotonicRecovery` across 4 write attempts (up to 2 commits/fence). | `AckBeforeSync` fault; 6 live crash-cut images (`commit_recovery.rs`) verified via `everystate conform`. |
| `formal/GroupCommit.tla` | 1,920 generated, 1,161 distinct, depth 20 | `TicketSafety`, `IntactPrefix`, `Preserved` across 4 tickets with overlapping publication and fsync. | `FailedTicket.cfg` fault; 4 live images covering success, short write, and sync error (`group_commit.rs`). |
| `formal/BackupGC.tla` | 2,575,394 generated, 505,798 distinct, depth 57 | `LiveChunks` across 3 contents, 4 addresses, reader/writer/collector lease loss, and pending PUT claims. | `StaleDelete`, `ReusePending`, `UnclaimedPublish`, `RetriedPublish`; live lease-break tests (`gc_lease.rs`). |

Before trace replay, `scripts/check-tla-traces.py` validates that each of the 13 recorded
live scenarios reaches its expected terminal state through the prescribed action sequence
and verifies that every shorter prefix and mutated terminal observation fails the check.

### Additional verification tracks

Beyond the three implemented TLA+ protocol models, the X20 design defines bounded and
mechanized verification targets for remaining high-risk subsystems:

- **Snapshot and compaction concurrency:** exhaustive interleaving tests (Loom or Shuttle)
  covering `ArcSwap` publish paths, generation pinning, and concurrent `sparkles check`.
- **On-disk decoders and budget admission:** Kani bounded proofs and `cargo-fuzz` targets
  confirming panic-free decoding, strict unknown-version refusal, and zero allocation past
  `sparkles-budget` admission limits with full credit return.
- **Policy, incremental maintenance, and reasoning proofs:** Alloy or TLA+ access-control
  policy verification, mechanized proofs (Lean or Isabelle) for incremental view maintenance,
  demand/magic-set rewriting, and the rooted OWL DL calculus, plus TLA+ branch-merge and
  replication convergence models and algebraic query-rewrite property tests.

Sources: [`formal/README.md`](../../../formal/README.md),
[`docs/specs/X20-formal-verification/SPEC.md`](../../specs/X20-formal-verification/SPEC.md),
[`docs/api-compatibility.toml`](../../api-compatibility.toml),
[`vendor/spargebra/PATCHED.md`](../../../vendor/spargebra/PATCHED.md), and
[`scripts/ci.sh`](../../../scripts/ci.sh).

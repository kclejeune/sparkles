---
description: JVM reference for sparkles-jena (Apache Jena DatasetGraph over JNI/JNA), ARQ fallback modes, and the libsparkles_ffi C merge-gate ABI.
---

# JVM and Apache Jena library

`sparkles-jena` implements Apache Jena's `DatasetGraph` over the Rust engine using
`crates/sparkles-ffi`, UniFFI, and JNA. Persistent directories open standalone in the JVM
under `sparkles.lock`; to query a running `sparkles serve` process from Java or Kotlin, use
Apache Jena's standard `RDFConnection` over HTTP. Worked recipes live in
[USAGE.md](../../USAGE.md#jvm-apache-jena).

## Installation

Requires Java 17 or later (tested against Apache Jena 5.6 on Java 17 and Jena 6.2 on Java
21; on Java 24 or later pass `--enable-native-access=ALL-UNNAMED`):

```sh
mise run jvm:build            # builds jvm/sparkles-jena/build/libs/sparkles-jena-0.1.1-rc.2.jar
# Or build with Nix:
nix build .#sparkles-jena
```

Runtime dependencies are `sparkles-jena-natives`, `jena-arq`, JNA, Kotlin stdlib, and
JSpecify. The `sparkles-jena-all` fat JAR bundles the SDK, dependencies, and native
libraries for drop-in Apache Fuseki deployment. Override native library extraction with
`-Dsparkles.native.dir` or `-Dsparkles.native.path`.

## Quick start

Open a persistent local directory (or `SparklesDatasets.memory()` for an in-memory store),
wrap it as a Jena `Dataset`, run a transaction, and query with ARQ:

```java
import java.nio.file.Path;
import org.apache.jena.query.Dataset;
import org.apache.jena.query.DatasetFactory;
import org.apache.jena.query.QueryExecution;
import org.apache.jena.query.ReadWrite;
import org.apache.jena.update.UpdateAction;
import io.github.kclejeune.sparkles.jena.DatasetGraphSparkles;
import io.github.kclejeune.sparkles.jena.SparklesDatasets;

try (DatasetGraphSparkles dsg = SparklesDatasets.open(Path.of("catalog"))) {
    Dataset ds = DatasetFactory.wrap(dsg);
    ds.begin(ReadWrite.WRITE);
    try {
        UpdateAction.parseExecute(
            "INSERT DATA { <https://example.org/a> <https://example.org/name> \"Alpha\" }",
            ds
        );
        ds.commit();
    } finally {
        ds.end();
    }

    try (QueryExecution qe = QueryExecution.dataset(ds)
            .query("SELECT ?s ?name WHERE { ?s <https://example.org/name> ?name }")
            .build()) {
        qe.execSelect().forEachRemaining(System.out::println);
    }
}
```

## Configuration and ARQ fallback

Configure opens through `SparklesOptions.builder()`:

| Option | Default | Behaviour |
|---|---|---|
| `fallback` | `AUTO` | `AUTO` runs queries natively and falls back to Jena ARQ for Java-only functions; `NEVER` rejects ARQ fallback; `ALWAYS` routes through ARQ. |
| `unionDefaultGraph` | `false` | Treats the default graph as the union of all named graphs. |
| `blankNodeLabels` | `DATASET` | Scopes blank-node labels to the `DATASET` or `TRANSACTION`. |
| `autocommit` | `false` | Permits writes outside an explicit Jena transaction (`false` throws `JenaTransactionException`). |
| `readOnly` | `false` | Opens the store read-only and refuses mutations. |
| `outboundPolicy` | `OPEN` | Controls outbound `SERVICE` and `LOAD` calls (`OPEN` or `SERVER`). |
| `termCacheSize` | `262144` | Maximum cached Jena `Node` to Sparkles term translations. |

## Transactions, handles, and Jena differences

- **Transactions:** supports Jena `begin`, `commit`, `abort`, `end`, `READ_PROMOTE`, and
  `READ_COMMITTED_PROMOTE`. `add` and `delete` buffer in batches of 4,096 quads, flushing
  before reads and on commit. `dsg.loadFiles(paths)` runs one bulk commit,
  `dsg.containsAll(quads)` batches membership tests, and `dsg.lastReceipt()` returns the
  calling thread's latest `CommitReceipt`.
- **Sparkles handles:** `SparklesCatalog.open`, `dsg.history()`, `dsg.snapshots()`,
  `dsg.branches()`, `dsg.gate()`, `dsg.reasoning()`, `dsg.ontology()` (transactional
  `OntModel` views plus `keptClassification()`, `keptAxioms`, `keptEntity`, `classify`),
  `dsg.validation()`, `dsg.schema()`, `dsg.indexes()`, `dsg.views()`, `dsg.live()`,
  `dsg.queries()`, `dsg.mappings()`, `dsg.graphql()`, `dsg.evidence()`, `dsg.jobs()`,
  `dsg.backups(repo)`, `dsg.settings()`, Fuseki assembler, and TDB2 import (requires
  `jena-tdb2` on classpath).
- **Differences from TDB2:** Sparkles preserves exact literal lexical forms, skips empty
  write commits, and aborts the enclosing transaction when a SPARQL Update fails.
- **Custom functions:** Java scalar and aggregate functions registered in Jena ARQ execute
  in batches; JVM property functions are not supported.

## Ownership, memory, and exceptions

- **Shared JVM handles:** multiple opens of one directory inside the same JVM share one
  native handle and release `sparkles.lock` when the last handle closes. Cross-process lock
  contention throws `SparklesDatasetLockedException`.
- **Iterators and native heap:** always close or exhaust `find` iterators so pinned commits
  release promptly. Native query memory sits outside JVM `-Xmx` and is bounded by
  `Sparkles.MAX_MEMORY_BYTES`.
- **Exceptions:** exceptions extend Apache Jena base classes and implement `SparklesError`:
  `SparklesQueryParseException` (`QueryParseException`), `SparklesRiotException`
  (`RiotException`), `QueryCancelledException`, `SparklesBudgetExceededException` and
  `SparklesUnsupportedException` (`QueryExecException`), `SparklesTransactionException`
  (`JenaTransactionException`), and `SparklesStorageException` /
  `SparklesDatasetLockedException` (`JenaException`).
- **Limits:** musl Linux JVM builds, table loaders, Arrow exports, stored-query list
  parameters, and ordered live-query position resume are not supported. Failed algorithm
  write-backs can leave partial batches. See [Limits and tradeoffs](../limits.md#libraries-server-and-deployment).

## C merge-gate interface

`libsparkles_ffi` (the native shared library shipped with `sparkles-jena`) exports a narrow
C ABI in [`crates/sparkles-ffi/include/sparkles.h`](../../../crates/sparkles-ffi/include/sparkles.h)
for running merge gates on an existing local database. It opens no new stores and runs no
queries or updates.

| C functions | Behaviour |
|---|---|
| `sparkles_abi_version` | Matches the loaded library against `SPARKLES_C_ABI_VERSION`. |
| `sparkles_dataset_open`, `sparkles_dataset_close` | Opens an existing directory under `sparkles.lock` (`SPARKLES_OPEN_READ_ONLY` refuses writes). |
| `sparkles_operation_new`, `_cancel`, `_free` | Attaches cross-thread cancellation and deadlines to gate calls. |
| `sparkles_gate_get`, `_set`, `_runs`, `_merge` | Reads or sets required suites, pages run records, and merges with overrides (JSON payloads). |
| `sparkles_error_status`, `_code`, `_message`, `_details` | Inspects errors (`gate-failed` details hold the gate verdict; panics return `SPARKLES_PANIC`). |

Callers must free every returned string, error, and handle through the matching library
free function. Null pointers and non-UTF-8 strings are rejected. See
[USAGE.md](../../USAGE.md#merge-gates-from-c).

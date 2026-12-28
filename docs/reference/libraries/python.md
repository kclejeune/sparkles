---
description: Python reference for the native sparkles PyO3 binding, sparkles.aio async interface, Arrow exports, and rdflib store plugin.
---

# Python library

The `sparkles` Python package embeds the Rust engine in process via PyO3 (CPython 3.10 or
later, `abi3` wheel), exposing synchronous (`sparkles`), asynchronous (`sparkles.aio`), and
`rdflib` store interfaces. Persistent directories open standalone under `sparkles.lock` and
conflict with a running `sparkles serve` on the same path; to talk to a live server from
Python, use standard SPARQL HTTP clients or the MCP interface. Worked recipes live in
[USAGE.md](../../USAGE.md#python).

## Installation

Build and install the wheel from source or via Nix:

```sh
mise run py:build
pip install target/wheels/sparkles_rdf-*.whl
# Or build with Nix:
nix build .#sparkles-py
```

Type stubs are packaged in `sparkles/_sparkles.pyi` and `sparkles/aio.pyi`. Arrow exports
(`select(...).arrow(...)` and `export_projection`) require `pyarrow`.

## Synchronous and asynchronous quick start

Open a persistent local directory (or call `sparkles.Dataset()` for an in-memory store),
write inside a transaction, and query:

```python
import sparkles

ds = sparkles.Dataset("./catalog")  # acquires ./catalog/sparkles.lock
with ds.transaction() as tx:
    tx.update('INSERT DATA { <https://example.org/a> <https://example.org/name> "Alpha" }')

for row in ds.select("SELECT ?s ?name WHERE { ?s <https://example.org/name> ?name }"):
    print(row["s"], row["name"])

ds.close()
```

Use `sparkles.aio.Dataset` in `asyncio` services. Native engine work runs on a dedicated
worker bound to the event loop, releasing the GIL during execution:

```python
import asyncio
import sparkles.aio


async def main() -> None:
    async with sparkles.aio.Dataset("./catalog") as ds:
        async with ds.transaction(timeout=5.0) as tx:
            await tx.update('INSERT DATA { <https://example.org/b> <https://example.org/name> "Beta" }')
        async with (await ds.select_cursor(
            "SELECT ?s ?name WHERE { ?s <https://example.org/name> ?name }",
            batch_rows=256,
            batch_bytes=1 << 20,
        )) as cursor:
            async for row in cursor:
                print(row.as_dict())


asyncio.run(main())
```

## Entry points and handles

`sparkles.Dataset` and `sparkles.aio.Dataset` expose all 26 dataset handles, plus
`sparkles.Catalog` for multi-dataset directories and an `rdflib` backend plugin that
delegates SPARQL execution directly to Sparkles.

| Handle or method | Purpose | Sync and async support |
|---|---|---|
| `Dataset()`, `Dataset(path)`, `Catalog(dir)` | Open in-memory store, persistent local store, or catalog directory. | Both (`aio` opens lazily on first await or `async with`). |
| `query`, `select`, `ask`, `construct`, `select_cursor`, `graph_cursor` | Execute SPARQL and stream bounded batches (`row["var"]`, `row[0]`, `row.as_dict()`). | Both. |
| `select(q).arrow(mode)` | Export typed Arrow streams consumable by PyArrow, Polars (`pl.DataFrame`), and DuckDB. | Both (`pyarrow` required). |
| `update`, `transaction`, `add`, `remove`, `load_files`, `apply_patch`, `dump` | Atomic writes, bulk loads, RDF Patch, and cancellable dumps. | Both. |
| `history`, `snapshots`, `branches`, `gate` | Commit inspection, diffs, pins, three-way merges, and merge gates. | Both. |
| `reasoning`, `ontology`, `validation`, `schema` | Materialization, query-time reasoning, frozen hashable OWL `Axiom` objects, kept classification, SHACL, ShEx, write guards. | Both. |
| `indexes.text`, `indexes.vector`, `indexes.geo` | BM25F full-text, HNSW vector, and GeoSPARQL spatial index management and search. | Both. |
| `algorithms`, `algorithms.export_projection` | Run CSR graph algorithms, manage projections, and export node or edge Arrow tables (`sparkles.projections`). | Both. |
| `views`, `live`, `queries`, `mappings`, `graphql` | Incremental materialized views, live deltas (`reset` resume), stored queries, R2RML/RML/YARRRML, GraphQL. | Both. |
| `agent_memory`, `evidence`, `forms`, `graph`, `jobs`, `backups`, `settings` | Cited agent memory, evidence workflows, SHACL forms, graph groups or facets, durable jobs, backups, dataset settings. | Both. |

## Ownership, cancellation, and errors

- **Lock lifecycle:** close retained async cursors and transactions with `async with` or
  `await cursor.aclose()`, and call `ds.close()` or `await ds.aclose()` before reopening
  the same directory.
- **Cancellation and GIL:** native Rust calls release the Python GIL. Pass a
  `sparkles.CancelToken` (`cancel=`) to cancel queries, mappings, or dumps from another
  thread; Ctrl-C raises `KeyboardInterrupt`.
- **Exception hierarchy:** every error inherits from `sparkles.SparklesError` and standard
  Python exception classes where applicable:
  - `SparqlSyntaxError`, `RdfSyntaxError` (`SyntaxError`)
  - `InvalidInputError` (`ValueError`), `UnsupportedError` (`NotImplementedError`)
  - `QueryTimeoutError` (`TimeoutError`), `NotFoundError` (`LookupError`)
  - `StorageError`, `DatasetLockedError` (`OSError`)
  - `ConflictError`, `BudgetExceededError`, `CancelledError`, `PermissionDeniedError`,
    `ServiceError`, `WriteRejectedError`
- **Limits:** PyPy and free-threaded CPython builds are unsupported, custom Python query
  functions are not exposed, and ordered live queries resume with a `reset`. See
  [Limits and tradeoffs](../limits.md#libraries-server-and-deployment).

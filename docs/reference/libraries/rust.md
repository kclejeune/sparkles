---
description: Rust reference for the embedded sparkles crate (local directories and in-memory stores) and the sparkles-client HTTP crate.
---

# Rust libraries

Sparkles provides two Rust crates. `sparkles` embeds the RDF engine in process against a
local directory or in-memory store (acquiring `sparkles.lock` on persistent paths).
`sparkles-client` talks to `sparkles serve` or any SPARQL 1.1 Protocol server over HTTP
without pulling in the storage engine. Worked examples live in
[USAGE.md](../../USAGE.md#embedding-the-library).

## Installation and Cargo features

Add either or both crates from the repository:

```toml
[dependencies]
sparkles = { git = "https://github.com/kclejeune/sparkles", features = ["full"] }
sparkles-client = { git = "https://github.com/kclejeune/sparkles" }
```

`sparkles` enables no optional Cargo features by default and leaves the global allocator to
the embedding application. `sparkles-client` enables the `blocking` feature by default
(`sparkles_client::blocking::Client`) alongside its Tokio async API, with optional `gzip`,
`zstd`, and `brotli` response decompression features.

| `sparkles` feature | Enabled subsystem |
|---|---|
| `text`, `text-cjk-dict` | BM25F full-text search and optional CJK dictionary analyzers. |
| `geo`, `geo-proj4`, `geo-epsg` | GeoSPARQL spatial index, proj4 transforms, and built-in EPSG registry. |
| `reasoning`, `ontology` | Forward and demand reasoning, OWL 2 ontology API, and EL/DL classification. |
| `shacl`, `shex` | SHACL and ShEx validators and persisted write-time guards. |
| `graphql`, `cypher` | GraphQL mapping execution and read-only openCypher engine. |
| `backup`, `backup-s3`, `backup-encryption`, `backup-gcs`, `backup-azure` | Deduplicated backup repositories and cloud object-store backends. |
| `mapping-sqlite`, `mapping-parquet`, `fmt`, `zstd`, `brotli` | Tabular mapping sources, formatter or linter API, and archive codecs. |
| `full` | Server feature set (all features above except `text-cjk-dict`, `geo-epsg`, `backup-encryption`, `backup-gcs`, and `backup-azure`). |

`Dataset::open` loads RDFS-on-read settings, stored queries, and reasoning records
automatically. If a persisted store configures a write-time validation guard
(`validation.json`) without the matching `shacl` or `shex` Cargo feature compiled in, writes
fail closed with `Error::GuardMissing` (`guard-missing`).

## Embedded `sparkles` quick start

Open a local persistent directory or create an in-memory dataset, run a write transaction,
and evaluate a SPARQL query. `Dataset::select` materializes its solutions in memory; use
`Dataset::select_cursor` to stream large result sets:

```rust
use sparkles::{Dataset, Error};

fn main() -> Result<(), Error> {
    let ds = Dataset::open("./catalog")?; // acquires ./catalog/sparkles.lock
    ds.transaction(|tx| {
        tx.update("INSERT DATA { <https://example.org/a> <https://example.org/name> \"Alpha\" }")?;
        Ok(())
    })?;

    let rows = ds.select("SELECT ?s ?name WHERE { ?s <https://example.org/name> ?name }")?;
    for row in rows {
        println!("{row:?}");
    }
    Ok(())
}
```

Use `Dataset::memory()` for transient stores with no directory lock, and `Catalog::open` to
manage multiple named datasets under one directory.

## Remote `sparkles-client` quick start

Connect to a running `sparkles serve` process over HTTP without taking any local directory
lock:

```rust
use sparkles_client::Client;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::from_env()?; // reads SPARKLES_SERVER and SPARKLES_TOKEN
    let ds = client.dataset("books");
    let rows = ds
        .select("SELECT ?s WHERE { ?s ?p ?o } LIMIT 10")
        .await?
        .collect()
        .await?;
    println!("rows: {}", rows.len());
    Ok(())
}
```

Use `Client::builder(url).saved_credentials().build()` for explicit URLs, `Endpoint::new(url)`
for generic SPARQL 1.1 servers, and `Endpoint::fuseki(base, name)` for Apache Jena Fuseki.

## Entry points and handles

| Area | Embedded (`sparkles`) | HTTP (`sparkles-client`) |
|---|---|---|
| Opening stores | `Dataset::open`, `Dataset::memory`, `Catalog::open` | `Client::from_env`, `Client::builder`, `client.dataset(name)` |
| SPARQL queries | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` | `ds.query`, `ds.select`, `ds.ask`, `ds.construct`, `ds.query_with` |
| Streaming cursors | `ds.select_cursor`, `ds.select_cursor_with` (default 4,096 rows, 1 MiB IDs) | `QueryResults::Solutions` and `Graph` stream; dropping cancels |
| Writes and transactions | `ds.update`, `ds.transaction(\|tx\| ...)`, `ds.apply_patch` | `ds.update`, `ds.batch()...commit()`, `WriteOptions::new().if_match` |
| Bulk I/O and Graph Store | `ds.load_file`, `ds.load_str`, `ds.load_bytes`, `ds.dump` | `ds.get_graph`, `put_graph`, `post_graph`, `delete_graph`, `upload` |
| Fluent builders and stored | `sparkles::querybuilder` (`SelectBuilder`, `UpdateBuilder`) | `ds.run_stored(name, params)` |
| History and branches | `ds.history()`, `ds.snapshots()`, `ds.branches()`, `ds.gate()` | `At::Commit(n)`, commit and branch admin methods |
| Reasoning, ontology, guards | `ds.reasoning()`, `ds.ontology()`, `ds.validation()` | Typed admin endpoints and `client.wait_for_task` |
| Search, views, memory | `ds.indexes()`, `ds.views()`, `ds.live()`, `AgentMemory` | Typed search/view methods; `client.call_json` for other routes |
| Custom query functions | Register batched scalar, aggregate, and property functions | Executed server-side |

## Errors, timeouts, and retries

- **Embedded errors:** fallible calls return `sparkles::Error`, exposing a stable
  kebab-case `Error::code()` and `sparkles::error_class::ErrorCategory`. Pass query
  budgets, cancellation tokens, and timeouts through `ds.query_options()`.
- **HTTP retries and security:** `sparkles-client` retries connection errors, `429`, and
  `503` (honoring `Retry-After`) up to three times by default without retrying uncertain
  writes. Enable client-side rate-limit pacing with `ClientBuilder::rate_limit`.
  `sparkles-client` refuses to send credentials over plain non-loopback HTTP unless
  `allow_insecure_http()` is set explicitly.
- **Unmapped HTTP routes:** GraphRAG, durable jobs, history retention, change or merge
  requests, ontology typeahead, and streamed change feeds use `client.call_json` or plain
  HTTP requests.
- **Concurrency caveat:** direct embedded `BranchSet` mutations check conflicts on the
  calling thread only; synchronize concurrent branch writes or route them through
  `sparkles serve`. See [Limits and tradeoffs](../limits.md#libraries-server-and-deployment).

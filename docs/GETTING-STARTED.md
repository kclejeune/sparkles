---
description: Build or deploy Sparkles, load and query a first dataset, check engine compatibility, secure a server and configure backups.
---

# Getting started and operations

> Sparkles is experimental with no released packages, and its on-disk format, HTTP API, CLI and library APIs can change between commits without a migration path. Keep original source data and the pipeline to regenerate it, as backups restore within a compatible build without guaranteeing forward compatibility.

```mermaid
flowchart LR
    install["1. Install · Source, Docker or Nix"] --> open["2. Open Store or Start Server"]
    open --> query["3. Load and Query · SPARQL and Update"]
    query --> explore["4. Explore · Web UI, MCP and Bindings"]
```

## Install and try Sparkles

The server, CLI and language bindings build from source in this repository. A single `sparkles` binary bundles the HTTP server, database management commands and Jena-compatible file tools.

### Build from source

Building the server requires the Rust toolchain pinned in `rust-toolchain.toml`, and Linux deployments also need system CA certificates. The embedded web UI at `/ui/` is optional and requires Node.js and pnpm before compiling the server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

The build writes `target/release/sparkles`. `sparkles help COMMAND` prints subcommand options, `sparkles completions` generates shell completions, and `sparkles man` writes manual pages. Repository contributors build through Mr. Boxington instead, as documented in the [development guide](DEVELOPMENT.md#building-from-source).

### Docker, Nix and Kubernetes

| Deployment target | Entry point | Guide |
|---|---|---|
| Docker | Build and run the unprivileged server and UI image with `docker compose up --build -d`. | [Docker](USAGE.md#docker) |
| Nix and NixOS | Launch with `nix run` or enable the hardened `services.sparkles` systemd module. | [Deploying on NixOS](USAGE.md#deploying-on-nixos) |
| Kubernetes | Deploy the single-replica StatefulSet chart from `deploy/helm/sparkles` with live config reload. | [Kubernetes (Helm)](USAGE.md#kubernetes-helm) |
| Embedded bindings | Build the Rust, Python, JVM (Jena `DatasetGraph`) or Node.js bindings from source. | [Libraries and integrations](integrations/README.md#libraries-and-bindings) |

The repository `Dockerfile` builds an unprivileged image containing the server and web UI, while `compose.yaml` binds it to loopback with a named volume; an `ocr` target also bundles document-ingestion OCR libraries.

```sh
docker compose up --build -d
curl -fsS localhost:3030/$/ping
```

The Nix flake packages `sparkles` with the web UI, shell completions and manual pages.

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
```

### Quickstart

This walkthrough loads a one-triple dataset, queries it in process, serves it over Fuseki protocols and commits an update. It assumes `sparkles` is on `PATH`.

1. Write a Turtle file and load it into a new store directory. `sparkles load` reads Turtle, N-Triples, N-Quads, TriG, RDF/XML and JSON-LD, compressed or uncompressed, switching to the parallel bulk path for large inputs.

   ```sh
   cat > books.ttl <<'EOF'
   <https://example.org/book> <https://example.org/title> "A book" .
   EOF
   sparkles load --loc ./books books.ttl
   ```

2. Query the dataset directly in process. The command outputs the CSV header `n` and one row containing `1`.

   ```sh
   sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

3. Start the HTTP server. `sparkles serve` mounts each `--loc NAME=DIR` dataset at `/NAME` and binds to `127.0.0.1:3030` by default.

   ```sh
   sparkles serve --data ./data --loc books=./books
   ```

4. Query the SPARQL endpoint from a second terminal. Standard SPARQL 1.1 clients, including Jena's `RDFConnection`, receive the same CSV result.

   ```sh
   curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

5. Commit new triples with SPARQL Update locally or over HTTP. Every write with net changes produces a durable, sequentially numbered commit.

   ```sh
   curl -fsS localhost:3030/books/update \
     --data-urlencode 'update=INSERT DATA { <https://example.org/b2> <https://example.org/title> "Another" }'
   ```

Datasets open asynchronously after the server binds its socket. Requests to an opening dataset return `503` with `Retry-After`, and `/$/ready` reports each dataset as opening, open or failed. Because the server holds an exclusive lock on open datasets, send queries over HTTP while it runs or stop the server before invoking local `--loc` commands.

Offline loading, dumping, compaction and inspection are covered in [command-line tools](USAGE.md#command-line-tools), and [Core concepts](CONCEPTS.md) introduces the datasets, commits and branches behind these commands. When compiled with UI assets, the embedded web workbench serves at `http://localhost:3030/ui/` for interactive SPARQL querying, graph exploration, history and administration ([Web UI tour](visualization/README.md#web-ui-tour)).

![The SPARQL query editor showing a grouped SELECT query, execution phase timings and tabular results](images/query.png)

![The Explore resource view rendering Atlas Open Data Foundation as an interactive graph beside its properties and incoming references](images/explore.png)

## Evaluate compatibility

Check feature scope, engine differences and measured tradeoffs before migrating an existing RDF workload or Jena/Fuseki application.

| Reference | Scope covered |
|---|---|
| [Capability status](FEATURES.md#capability-status) | Separates shipped capabilities from partial and planned work, linking each category's known gaps. |
| [Sparkles compared](COMPARISON.md) | Details feature differences and intentional divergences against Apache Jena/Fuseki, QLever, Fluree and Oxigraph. |
| [Benchmark summary](BENCHMARKS.md) | Reports measured query, load, write and memory performance alongside [measured losses](BENCHMARKS.md#known-tradeoffs) and scale limits. |

## Secure a server

Without authentication configured, any reachable client can read, write and administer every dataset. Sparkles refuses to bind a non-loopback address without authentication unless explicitly configured to allow an open network.

Complete these three controls before exposing a server beyond loopback:

1. Configure Basic credentials, Bearer tokens, OIDC or trusted proxy assertions, scoping grants by dataset, named graph or endpoint. Reverse proxies do not protect backend ports that clients can reach directly; see [network exposure](USAGE.md#network-exposure) and [authentication and access control](API.md#authentication-and-access-control).
2. Enable HTTPS termination directly in Sparkles through rustls or behind a locked-down proxy, as described in [TLS](USAGE.md#tls).
3. Set explicit query budgets and rate limits matched to workload size and caller trust, since several limits default to disabled or high thresholds in [limits that are off by default](USAGE.md#limits-that-are-off-by-default).

## Protect and recover data

| Practice | Tooling and verification | Guide |
|---|---|---|
| Backups and restore drills | Configure incremental, deduplicated filesystem or S3 repositories and verify restores in the target environment. | [Backup repositories](USAGE.md#backup-repositories) |
| Integrity checks | Run `sparkles check` to verify WAL checksums and commit sequence continuity. | [Checking a database](USAGE.md#checking-a-database) |
| Format upgrades | Inspect on-disk format versions and run documented migration commands between compatible builds. | [Upgrading databases](USAGE.md#upgrading-databases) |

Whole-server disaster recovery and a release compatibility contract remain planned. See the [operations guide](operations/README.md#operations) and [production readiness](ROADMAP.md#production-readiness) for remaining operational scope.

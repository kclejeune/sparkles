---
description: Build Sparkles from source or run it with Docker, Nix or Kubernetes, load and query a first dataset, then evaluate compatibility, secure a server and plan backups.
---

# Getting started and operations

Sparkles is experimental with no released packages, and its on-disk format, HTTP API, CLI,
and library APIs can change between commits without a migration path. Keep original source
data and the pipeline to regenerate it. Backups restore within a compatible build without
guaranteeing forward compatibility.

## Install and try Sparkles

The server, the CLI and every language binding build from the repository. The single
`sparkles` binary contains the HTTP server, the database commands and the Jena-compatible
file tools.

### Build from source

The Rust toolchain that `rust-toolchain.toml` names builds the server, and Linux servers
also need the system CA certificates. The embedded web UI at `/ui/` is optional, and
building it needs Node.js and pnpm before the server compiles.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

The build writes `target/release/sparkles`. `sparkles help COMMAND` prints the options of
a subcommand, `sparkles completions` generates shell completions, and `sparkles man`
generates manual pages. Contributors build through Mr. Boxington instead, as the
[development guide](DEVELOPMENT.md#building-from-source) describes.

### Docker, Nix and Kubernetes

The repository's `Dockerfile` builds an unprivileged image with the server and the web UI,
and `compose.yaml` binds it to loopback with a named volume. An `ocr` image target also
bundles the libraries for document ingestion with OCR.

```sh
docker compose up --build -d
curl -fsS localhost:3030/$/ping
```

The flake builds `sparkles` with the web UI, shell completions and manual pages, and the
NixOS module `services.sparkles` runs it as a hardened systemd service.

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
```

The Helm chart in `deploy/helm/sparkles` deploys a single-replica StatefulSet that reloads
its configuration live.

| Option | How to start | Guide |
|---|---|---|
| Docker | Run the repository image with `docker compose up --build -d`. | [Docker](USAGE.md#docker) |
| NixOS / Nix | Run directly with `nix run` or enable the NixOS module. | [Deploying on NixOS](USAGE.md#deploying-on-nixos) |
| Kubernetes | Install the chart from `deploy/helm/sparkles`. | [Kubernetes (Helm)](USAGE.md#kubernetes-helm) |
| Language bindings | Build the Rust, Python, JVM (Jena `DatasetGraph`), or Node.js bindings from source. | [Libraries and integrations](integrations/README.md#libraries-and-bindings) |

### Quickstart

This walkthrough creates a one-triple dataset, queries it locally, and then serves it with
Fuseki's protocols. It assumes `sparkles` is on the `PATH`.

1. Write a Turtle file and load it into a new database directory. `sparkles load` reads
   Turtle, N-Triples, N-Quads, TriG, RDF/XML and JSON-LD, compressed or not, and takes the
   parallel bulk path for large inputs.

   ```sh
   cat > books.ttl <<'EOF'
   <https://example.org/book> <https://example.org/title> "A book" .
   EOF
   sparkles load --loc ./books books.ttl
   ```

2. Query the database in process. The command prints the CSV header `n` and one row with
   `1`.

   ```sh
   sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

3. Start the server. `sparkles serve` opens each dataset named by `--loc NAME=DIR`, serves
   it at `/NAME`, and binds to `127.0.0.1:3030` by default.

   ```sh
   sparkles serve --data ./data --loc books=./books
   ```

4. In another terminal, send the same query to the dataset's SPARQL endpoint. Any SPARQL
   1.1 client works, including Jena's `RDFConnection`, and the response is the CSV header
   `n` and a row with `1`.

   ```sh
   curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

5. Write more data with SPARQL Update, locally or over HTTP. Every successful write is a
   durable, numbered commit.

   ```sh
   curl -fsS localhost:3030/books/update \
     --data-urlencode 'update=INSERT DATA { <https://example.org/b2> <https://example.org/title> "Another" }'
   ```

Datasets open asynchronously after the server binds its socket. A request to a dataset that
is still opening returns `503` with `Retry-After`, and `/$/ready` reports each dataset as
opening, open or failed. While running, the server holds an exclusive lock on its open
datasets, so query running datasets over HTTP or stop the server before running local
`--loc` commands. See [command-line tools](USAGE.md#command-line-tools) for offline
loading, dumping, compaction, and inspection. When built, the web UI is served at
`http://localhost:3030/ui/`. [Core concepts](CONCEPTS.md) explains the datasets, commits
and branches behind these commands.

## Evaluate compatibility

Before migrating an existing RDF workload or Jena/Fuseki application, check scope and
tradeoffs across three references:

* **[Capability status](FEATURES.md#capability-status)** separates shipped features from
  partially complete and planned work, and links to each category's known gaps.
* **[Sparkles compared](COMPARISON.md)** details feature differences against Apache
  Jena/Fuseki, QLever, Fluree, and Oxigraph, including deliberate divergences from Jena
  and QLever.
* **[Benchmark summary](BENCHMARKS.md)** reports measured query, load, write, and memory
  results alongside [measured losses](BENCHMARKS.md#where-sparkles-loses) and coverage
  limits.

## Secure a server

Without authentication configured, any reachable caller can read, write, and administer
datasets. Sparkles refuses to listen on a non-loopback address without authentication
unless configured to allow an open network.

Complete three steps before exposing a server beyond loopback.

1. **Configure authentication and grants.** Choose Basic credentials, Bearer tokens, OIDC,
   or trusted proxy assertions, and scope grants by dataset, named graph, or endpoint. A
   reverse proxy does not protect a backend port that clients can reach directly. See
   [network exposure](USAGE.md#network-exposure) and
   [authentication and access control](API.md#authentication-and-access-control).
2. **Enable TLS.** Terminate HTTPS directly in Sparkles with rustls or behind a locked-down
   proxy. See [TLS](USAGE.md#tls).
3. **Set explicit resource budgets.** Several query budgets and rate limits are disabled
   or generous by default. Configure them for the workload and caller trust level as
   described in [limits that are off by default](USAGE.md#limits-that-are-off-by-default).

## Protect and recover data

Operational tooling covers per-dataset backups, integrity verification, and format checks:

* **Backups and restore drills.** Configure filesystem or S3
  [backup repositories](USAGE.md#backup-repositories) for incremental, deduplicated
  backups, and test restores in the target environment before relying on them.
* **Integrity checks.** Run `sparkles check` to verify WAL checksums and commit
  continuity, as described in [checking a database](USAGE.md#checking-a-database).
* **Format upgrades.** Check stored format versions and run available migration commands
  documented in [upgrading databases](USAGE.md#upgrading-databases).

Whole-server disaster recovery and a release compatibility contract remain planned. See
the [operations guide](operations/README.md#operations) and
[production readiness](ROADMAP.md#production-readiness) for the remaining scope.

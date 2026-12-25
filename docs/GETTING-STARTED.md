---
description: Create and query a first dataset over HTTP or in the web UI, then find the guide for the next task.
---

# Getting started

Sparkles is a high-performance RDF database, OWL 2 reasoner, and ontology workbench written in Rust and shipped as a single binary. It combines traditional ontology authoring and management with modern database performance and git-like graph versioning in one cohesive toolset. Run the HTTP server when multiple clients or the web UI share a dataset, or embed a language binding when one application owns the store directory directly. Review the [design principles](FEATURES.md#design-principles) for how the components fit together, follow the [museum tutorial](examples/museum/README.md) for a guided walkthrough, or jump to the [CLI reference](USAGE.md) and [HTTP API](API.md).

> **Experimental software:** Keep source data and rebuild steps. On-disk formats and APIs can change without a migration path, and restores require a compatible build.

## Run Sparkles

[Install Sparkles](get-started/install.md) with Docker Compose, Kubernetes, Nix or a library, then start a server on port 3030.

### Docker Compose

[Start a container](get-started/install.md#docker-compose) with a named volume for the data.

### Kubernetes (Helm)

[Install the Helm chart](get-started/install.md#kubernetes-helm) with a persistent volume.

### Nix and NixOS

[Run the flake or the NixOS module](get-started/install.md#nix-and-nixos).

### Embedded libraries and HTTP clients

[Open a store from Rust, Python, the JVM or JavaScript](get-started/install.md#embedded-libraries-and-http-clients).

### Build from source

[The install guide](get-started/install.md#source-build) lists the toolchain and the build commands.

## First dataset over HTTP and the web UI

With a server listening on `http://localhost:3030` (from Docker Compose, Nix, or `sparkles serve --data ./data`), create a dataset, verify readiness, upload an RDF file, apply an update, and check the post-update count. Every step below works either with `curl` or through the workbench at `http://localhost:3030/ui/`.

1. **Create a persistent dataset and verify readiness.** Send a JSON request to `/$/datasets` (or open `http://localhost:3030/ui/` and choose **New dataset**), then confirm `/$/ready/catalog` returns `200`:

   ```sh
   curl -fsS -X POST http://localhost:3030/$/datasets \
     -H 'Content-Type: application/json' \
     -d '{"dbName":"catalog","dbType":"persistent"}'
   curl --retry 5 -fsS http://localhost:3030/$/ready/catalog
   ```

2. **Upload an RDF file.** Write a sample Turtle file (or use your own) and send it to the Graph Store Protocol endpoint (or use the dataset's **Upload** view in `/ui/`). `PUT` replaces the target graph's existing contents; use `POST` to append into an existing graph. Sparkles also reads N-Triples, N-Quads, TriG, RDF/XML, JSON-LD, and Jena binary formats, and accepts multipart file uploads at `POST /catalog/upload`:

   ```sh
   printf '%s\n' '<https://example.org/book> <https://example.org/title> "A book" .' > data.ttl
   curl -fsS -X PUT 'http://localhost:3030/catalog/data?default' \
     -H 'Content-Type: text/turtle' \
     --data-binary @data.ttl
   ```

3. **Update the dataset and verify the post-update count.** Run a SPARQL `SELECT` count, insert a second triple via `POST /catalog/update`, and confirm the count increases from `1` to `2`:

   ```sh
   curl -fsS http://localhost:3030/catalog/sparql \
     -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   curl -fsS -X POST http://localhost:3030/catalog/update \
     -H 'Content-Type: application/sparql-update' \
     --data-raw 'INSERT DATA { <https://example.org/book> <https://example.org/author> "M. Vale" }'
   curl -fsS http://localhost:3030/catalog/sparql \
     -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

   Open `http://localhost:3030/ui/` in a browser to browse classes and resources, run queries with visual profiles, inspect commit history, or start an isolated branch in the ontology workbench.

## Next steps

Move from a running server to guided workflows, security hardening, operations, and API references.

| Topic | What it covers | Guide |
|---|---|---|
| Museum tutorials | End-to-end walkthroughs covering branches, write-time SHACL baselines, OWL reasoning previews, cited memory, and evidence withdrawal. | [Catalog](examples/museum/README.md), [Ontology & validation](examples/museum/ontology-and-validation.md), [Memory & evidence](examples/museum/memory-and-evidence.md) |
| UI tour and gallery | Visual overview of `/ui/`, including query exploration, OWL 2/SHACL editing, and history diffs. | [UI tour and gallery](visualization/ui-tour.md) |
| Server and security | Authentication (OIDC, Bearer, mTLS, Basic), dataset and graph access control, TLS, and query budgets. | [Server and security](server/README.md) |
| Deploy and operate | Incremental backups, replication, integrity checks, upgrades, and operational monitoring. | [Deploy and operate](operations/README.md) |
| Benchmarks and adoption | Scoped query, bulk load, and OWL reasoning evidence alongside engine comparisons and compatibility boundaries. | [Benchmarks](BENCHMARKS.md), [Compare engines](COMPARISON.md), [Capability matrix](CAPABILITIES.md) |
| Reference and development | Complete CLI flags, HTTP contracts, runtime environment overrides, and contributor build and test setup. | [CLI reference](USAGE.md), [HTTP API](API.md), [Environment variables](ENVIRONMENT.md), [Development](DEVELOPMENT.md) |

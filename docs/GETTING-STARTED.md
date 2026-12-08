---
description: Build or deploy Sparkles, load and query a dataset, curate an OWL 2 ontology or SKOS vocabulary in the web workbench, check engine compatibility, secure a server and configure backups.
---

# Getting started and operations

> Sparkles is experimental with no released packages, and its on-disk format, HTTP API, CLI and library APIs can change between commits without a migration path. Keep original source data and the pipeline to regenerate it, as backups restore within a compatible build without guaranteeing forward compatibility.

```mermaid
flowchart LR
    install["1. Install · Source, Docker or Nix"] --> open["2. Open Store or Start Server"]
    open --> query["3. Load and Query · SPARQL and Update"]
    query --> explore["4. Explore · Web UI, MCP and Bindings"]
```

## On this page

| Section | What it covers |
|---|---|
| [Install and try Sparkles](#install-and-try-sparkles) | Build the server and CLI from source, launch with Docker, Nix or Kubernetes, or locate the Rust, Python, JVM and Node.js bindings. |
| [Quickstart](#quickstart) | Load a Turtle dataset, run an in-process SPARQL query, start the HTTP server and commit an update. |
| [Browse and curate an ontology](#browse-and-curate-an-ontology) | Load an OWL 2 ontology or SKOS vocabulary, open a session branch, run DL Query and merge changes in `/ui/`. |
| [Evaluate compatibility](#evaluate-compatibility) | Check capability maturity, engine differences and measured benchmark tradeoffs before migrating a workload. |
| [Secure a server](#secure-a-server) and [Protect and recover data](#protect-and-recover-data) | Configure authentication, TLS, query budgets, encrypted backups, integrity checks and format upgrades. |

## Deep-dive guides by track

| Track | Focus | Guide |
|---|---|---|
| Ontology workbench | Edit OWL 2 ontologies, SKOS vocabularies and SHACL shapes in `/ui/` with live classification, DL Query, branches and explanations. | [Ontology workbench](visualization/ontology-workbench.md) |
| AI agents and GraphRAG | Wire scoped MCP tool profiles, cited agent memory, Leiden GraphRAG community reports, verified `ask` and scratch-branch handoffs. | [AI and agents](ai/README.md) |
| SPARQL and reasoning | Run SPARQL 1.0–1.2, Fuseki endpoints, Apache Jena `DatasetGraph`, disk-spilling execution and incremental RDFS or OWL reasoning. | [Querying](querying/README.md) and [Reasoning](reasoning/README.md) |
| Search and spatial | Combine BM25 full-text search, quantized HNSW vectors, reciprocal rank fusion, weighted paths, graph algorithms and GeoSPARQL 1.1. | [Search and graph analysis](search/README.md) |
| Versioning and branches | Use immutable commits, `AS OF` time travel, Git-style branches, SSE change feeds, diffs and Git exports. | [Versioning and branches](storage/versioning.md) |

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

## Browse and curate an ontology

Sparkles pairs live OWL 2 classification, SHACL 1.2 and ShEx 2.2 write guards and Git-style branching with an embedded browser workbench at `/ui/` for ontologists, taxonomists and vocabulary curators. This walkthrough loads an OWL 2 ontology or SKOS vocabulary, opens a branch, queries inferred superclasses with DL Query, previews an edit and merges back to `main`. It assumes `sparkles` is built with web UI assets (`pnpm -C ui install && pnpm -C ui build` before compiling `sparkles-server`, or launched through Docker or Nix).

1. Load an OWL 2 ontology or SKOS vocabulary into a local store directory. `sparkles load` reads `.owl`, `.rdf`, `.ttl`, `.ofn`, `.nt`, `.nq`, `.trig` and `.jsonld` files across RDF/XML, Turtle, OWL 2 Functional-Style Syntax and JSON-LD, including OBO ontologies distributed in OWL or Functional-Style Syntax and SKOS concept schemes in Turtle.

   ```sh
   sparkles load --loc ./uni university.owl
   ```

   To enforce schema constraints on every commit, attach a SHACL or ShEx write guard before serving or enable the built-in SKOS Reference shapes from the Thesaurus editor later.

   ```sh
   sparkles settings validation set --loc ./uni --mode reject --shapes shapes.ttl
   ```

2. Start the server and open the embedded workbench in a browser. The Ontology editor lives at `http://localhost:3030/ui/workbench/ontology?ds=uni`, the read-focused OLS-style term browser lives at `http://localhost:3030/ui/browse?ds=uni` and the SKOS Thesaurus editor lives at `http://localhost:3030/ui/workbench/thesaurus?ds=uni`.

   ```sh
   sparkles serve --data ./data --loc uni=./uni
   ```

3. Open an isolated working branch so edits stay off `main` until reviewed. Select **Start session** in the top bar of the Ontology, Browse or Thesaurus editor to create a session branch, or create a named branch offline before serving with `sparkles branch create --loc ./uni review-faculty`.

4. Inspect inferred superclasses and run a live DL Query. In the Ontology editor, toggle **Inferred** beside the class tree to compare asserted and classifier-inferred hierarchies computed by the native OWL 2 EL, Horn-SHIQ and bounded DL classifier. Open the **DL Query** tab and evaluate a Manchester class expression such as `Person and (teaches some Course)` to list equivalent classes, superclasses, subclasses and instances alongside the reasoning tier and completeness badge. The CLI exposes the same workflows through `sparkles ontology classify` and `sparkles ontology dl-query`.

5. Edit a class axiom or SKOS concept on the branch. In **Ontology**, select a class to edit multilingual annotations, labels and Manchester-syntax `SubClassOf`, `EquivalentTo` or `DisjointWith` axioms on its frame, or switch to **Browse** and choose **Edit** for in-place term curation. For SKOS vocabularies, open **Thesaurus** to edit multilingual and SKOS-XL labels, drag concepts to move them across a polyhierarchical tree and run the **Validation** tab's built-in SKOS Reference checks.

6. Preview the commit, entailment diff and validation checks. Every workbench edit opens a dry-run preview showing the exact OWL axioms and subject-grouped triples added or removed before writing a commit. Open the dataset **Merge** view and enable **Include reasoning changes** to review the branch's entailment diff, inspect inferred edges in **Explore** with the **Why?** derivation panel and run SHACL, ShEx or OWL 2 RL checks in the **Validate** panel.

7. Merge the reviewed branch into `main`. Resolve any per-triple conflicts in the Merge preview and commit the merge atomically in the browser, or merge locally with `sparkles merge --loc ./uni review-faculty`.

The [Web UI tour](visualization/README.md#web-ui-tour) documents the Ontology, Browse, Thesaurus, SHACL shape and form editors in detail, the [OWL 2 ontologies guide](reasoning/owl-classification.md#owl-2-ontologies) covers classification tiers, DL Query and ROBOT-compatible pipelines, [Write-time validation](reasoning/validation.md#write-time-validation) documents SHACL and ShEx commit guards and [Branches and merges](USAGE.md#branches-and-merges) covers branch commands and conflict rules.

## Evaluate compatibility

Check feature scope, engine differences and measured tradeoffs before migrating an existing RDF workload or Jena/Fuseki application.

| Reference | Scope covered |
|---|---|
| [Capability status](CAPABILITIES.md#capability-status) | Separates shipped capabilities from partial and planned work, linking each category's known gaps. |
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

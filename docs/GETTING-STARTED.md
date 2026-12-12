---
description: Build or deploy Sparkles, load and query a dataset, curate an OWL 2 ontology or SKOS vocabulary in the web workbench, check engine compatibility, secure a server and configure backups.
---

# Getting started and operations

> Sparkles is experimental with no released packages, and its on-disk format, HTTP API, CLI and library APIs can change between commits without a migration path. Keep original source data and the pipeline to regenerate it, as backups restore within a compatible build without guaranteeing forward compatibility.

```mermaid
flowchart TD
    install["1. Install · Source, Docker or Nix"] --> open["2. Open Store or Start Server"]
    open --> query["3. Load and Query · SPARQL and Update"]
    query --> explore["4. Explore · Web UI, MCP and Bindings"]
```

## On this page

| Section | What it covers |
|---|---|
| [Install and try Sparkles](#install-and-try-sparkles) | Build the server and CLI from source, launch with Docker, Nix or Kubernetes, or locate the Rust, Python, JVM and Node.js bindings. |
| [Quickstart](#quickstart) | Load a Turtle dataset, run an in-process SPARQL query, start the HTTP server and commit an update. |
| [Browse and curate an ontology](#browse-and-curate-an-ontology) | Classify a small ontology, try a SHACL guard and merge a label from a session branch in `/ui/`. |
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

1. Start in a fresh directory. Write a Turtle file and load it into a new store directory. `sparkles load` reads Turtle, N-Triples, N-Quads, TriG, RDF/XML and JSON-LD, compressed or uncompressed, switching to the parallel bulk path for large inputs.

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

4. Check readiness in a second terminal. Wait until `books` is open before querying.
   A dataset still opening returns `503` with `Retry-After`. While the server holds
   its exclusive lock, use HTTP for this dataset.

   ```sh
   curl --retry 5 -fsS 'http://localhost:3030/$/ready'
   ```

   Query the SPARQL endpoint. Standard SPARQL 1.1 clients, including Jena's `RDFConnection`, receive the same CSV result.

   ```sh
   curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

5. Commit new triples with SPARQL Update locally or over HTTP. Every write with net changes produces a durable, sequentially numbered commit.

   ```sh
   curl -fsS localhost:3030/books/update \
     --data-urlencode 'update=INSERT DATA { <https://example.org/b2> <https://example.org/title> "Another" }'
   ```

6. Repeat the query in step 4. The count is now `2`. Stop the server with Ctrl+C
   before reopening the directory locally or starting another server on port 3030.

Offline loading, dumping, compaction and inspection are covered in [command-line tools](USAGE.md#command-line-tools), and [Core concepts](CONCEPTS.md) introduces the datasets, commits and branches behind these commands. When compiled with UI assets, the embedded web workbench serves at `http://localhost:3030/ui/` for interactive SPARQL querying, graph exploration, history and administration ([Web UI tour](visualization/README.md#web-ui-tour)).

![The SPARQL query editor showing a grouped SELECT query, execution phase timings and tabular results](images/query.png)

![The Explore resource view rendering Atlas Open Data Foundation as an interactive graph beside its properties and incoming references](images/explore.png)

## Browse and curate an ontology

This example uses a build with the [web UI](#build-from-source). Stop the books
server first and work in a fresh directory. A professor is a member of staff,
and every member of staff is a person.

```sh
cat > university.ttl <<'EOF'
@prefix ex: <https://example.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Person a owl:Class .
ex:Staff a owl:Class ; rdfs:subClassOf ex:Person .
ex:Professor a owl:Class ; rdfs:subClassOf ex:Staff .
EOF
sparkles load --loc ./uni university.ttl
sparkles ontology classify --loc ./uni --el-only --about https://example.org/Professor --format json
```

The EL classifier lists `Staff` as the direct parent of `Professor` and includes
`Person` among its superclasses. In the workbench, the **DL Query** expression
`<https://example.org/Professor>` asks about that same class.

### Optional write guard

The following SHACL shape requires an explicit label for each instance of
`Professor`. Install it before starting the server. The first update below
should fail validation and leave the graph unchanged.

```sh
cat > shapes.ttl <<'EOF'
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<urn:FacultyShape> a sh:NodeShape ;
    sh:targetClass <https://example.org/Professor> ;
    sh:property [ sh:path rdfs:label ; sh:minCount 1 ] .
EOF
sparkles settings validation set --loc ./uni --mode reject --shapes shapes.ttl
sparkles update --loc ./uni 'INSERT DATA { <urn:ada> a <https://example.org/Professor> }'
```

Add the type and label in one transaction to satisfy the guard.

```sh
sparkles update --loc ./uni 'INSERT DATA {
  <urn:ada> a <https://example.org/Professor> ;
    <http://www.w3.org/2000/01/rdf-schema#label> "Ada" .
}'
```

### Review and merge a label

```sh
sparkles serve --data ./data --loc uni=./uni
```

1. Open `http://localhost:3030/ui/workbench/ontology?ds=uni` and select **Start session**.
   Keep the session branch selected throughout the edit.
2. Select `Professor` and add the English label “Professor”. Preview the added
   `rdfs:label` triple and commit it on the session branch.
3. In **Merge**, select that session branch as the source and `main` as the target.
   Review the label addition and merge. Reopen `Professor` on `main` to see the label.

For a SKOS dataset, open **Thesaurus**, select a concept and add an alternative
label. Preview the `skos:altLabel` addition and run the **Validation** checks before merging.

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

Keep the originals, regeneration steps and a compatible build. Backup and spill
encryption are optional. Use host storage encryption for live indexes, vocabulary
and write-ahead logs.


| Practice | Tooling and verification | Guide |
|---|---|---|
| Backups and restore drills | Configure incremental, deduplicated filesystem or S3 repositories and verify restores in the target environment. | [Backup repositories](USAGE.md#backup-repositories) |
| Integrity checks | Run `sparkles check` to verify WAL checksums and commit sequence continuity. | [Checking a database](USAGE.md#checking-a-database) |
| Format upgrades | Inspect on-disk format versions and run documented migration commands between compatible builds. | [Upgrading databases](USAGE.md#upgrading-databases) |

Whole-server disaster recovery and a release compatibility contract remain planned. See the [operations guide](operations/README.md#operations) and [production readiness](ROADMAP.md#production-readiness) for remaining operational scope.

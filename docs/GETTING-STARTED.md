---
description: Build or deploy Sparkles, load and query a dataset, curate an OWL 2 ontology or SKOS vocabulary in the web workbench, check engine compatibility, secure a server and configure backups.
---

# Getting started and operations

Sparkles pairs an RDF database with an ontology workbench so schema changes, reasoning, and application queries share one versioned graph. See the [museum tutorial](examples/museum/README.md) for a guided walkthrough, or jump to the [CLI reference](USAGE.md) and [HTTP API](API.md).

> **Experimental software:** Keep source data and rebuild steps. On-disk formats and APIs can change without a migration path, and restores require a compatible build.

## Install and try Sparkles

One `sparkles` binary bundles the HTTP server, database CLI, and Jena-compatible file tools.

### Build from source

Requires the Rust toolchain in `rust-toolchain.toml` and system CA certificates on Linux. The optional `/ui/` web UI requires Node.js and pnpm before building the server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

Output binary: `target/release/sparkles`. Run `sparkles help COMMAND`, `sparkles completions`, or `sparkles man` for help, completions, and man pages.

### Docker, Nix and Kubernetes

| Target | Entry point | Guide |
|---|---|---|
| Docker | Unprivileged server + UI image (`ocr` target adds OCR); `compose.yaml` binds loopback with a named volume. | [Docker](USAGE.md#docker) |
| Nix / NixOS | Flake bundles `sparkles`, UI, completions, man pages; includes hardened `services.sparkles` module. | [Deploying on NixOS](USAGE.md#deploying-on-nixos) |
| Kubernetes | Single-replica StatefulSet Helm chart in `deploy/helm/sparkles` with live config reload. | [Kubernetes (Helm)](USAGE.md#kubernetes-helm) |
| Bindings | Rust, Python, JVM (Jena `DatasetGraph`), and Node.js bindings built from source. | [Libraries and integrations](integrations/README.md#libraries-and-bindings) |

```sh
docker compose up --build -d
curl -fsS localhost:3030/$/ping
```

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
```

### Quickstart

With `sparkles` on `PATH`, run these steps in a fresh directory:

1. Create a Turtle file and load it. `sparkles load` reads Turtle, N-Triples, N-Quads, TriG, RDF/XML, and JSON-LD (compressed or plain) and uses parallel bulk loading for large inputs.

   ```sh
   cat > books.ttl <<'EOF'
   <https://example.org/book> <https://example.org/title> "A book" .
   EOF
   sparkles load --create --loc ./books books.ttl
   ```

2. Query in process (prints CSV header `n` and row `1`):

   ```sh
   sparkles query --loc ./books --results csv 'SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

3. Start the server (mounts `--loc NAME=DIR` at `/NAME`, binds `127.0.0.1:3030`):

   ```sh
   sparkles serve --data ./data --loc books=./books
   ```

4. In another terminal, wait for readiness (`503` with `Retry-After` while opening) and query over HTTP (use HTTP while the server holds the directory lock):

   ```sh
   curl --retry 5 -fsS 'http://localhost:3030/$/ready'
   curl -fsS localhost:3030/books/sparql -H 'Accept: text/csv' \
     --data-urlencode 'query=SELECT (COUNT(*) AS ?n) { ?s ?p ?o }'
   ```

5. Commit a second triple with SPARQL Update (creates a durable numbered commit):

   ```sh
   curl -fsS localhost:3030/books/update \
     --data-urlencode 'update=INSERT DATA { <https://example.org/b2> <https://example.org/title> "Another" }'
   ```

6. Re-run step 4 (`n` is now `2`). Stop the server with `Ctrl+C` before reopening `./books` locally or reusing port 3030.

See [CLI tools](USAGE.md#command-line-tools), [Core concepts](CONCEPTS.md), and the [Web UI tour](visualization/README.md#web-ui-tour) (`http://localhost:3030/ui/`).

## Browse and curate an ontology

Stop the `books` server and run in a fresh directory using a build with the [web UI](#build-from-source):

```sh
cat > university.ttl <<'EOF'
@prefix ex: <https://example.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Person a owl:Class .
ex:Staff a owl:Class ; rdfs:subClassOf ex:Person .
ex:Professor a owl:Class ; rdfs:subClassOf ex:Staff .
EOF
sparkles load --create --loc ./uni university.ttl
sparkles ontology classify --loc ./uni --el-only --about https://example.org/Professor --format json
```

The EL classifier reports `Staff` as direct parent of `Professor` and `Person` as an inferred superclass. In the workbench, **DL Query** accepts `<https://example.org/Professor>`.

### Optional write guard

Install a SHACL shape requiring `rdfs:label` on `Professor`. The first update fails validation without modifying the graph:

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

Insert type and label together to pass:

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

1. Open `http://localhost:3030/ui/workbench/ontology?ds=uni` and click **Start session**.
2. Select `Professor`, add English label "Professor", preview `rdfs:label`, and commit on the session branch.
3. Open **Merge**, select session branch → `main`, review the diff, and merge.

For SKOS datasets, edit in **Thesaurus**, preview `skos:altLabel`, and run **Validation** before merging.

See [Web UI tour](visualization/README.md#web-ui-tour), [OWL 2 ontologies](reasoning/owl-classification.md#owl-2-ontologies), [Write-time validation](reasoning/validation.md#write-time-validation), and [Branches and merges](USAGE.md#branches-and-merges).

## Evaluate compatibility

Check coverage, divergences, and benchmarks before migrating an RDF or Jena/Fuseki workload:

- **[Capability status](CAPABILITIES.md#capability-status):** Feature maturity and limits.
- **[Sparkles compared](COMPARISON.md):** Differences from Jena/Fuseki, QLever, Fluree, and Oxigraph.
- **[Benchmark summary](BENCHMARKS.md):** Query, load, write, and memory numbers plus [known tradeoffs](BENCHMARKS.md#known-tradeoffs).

## Secure a server

Unauthenticated servers grant full read, write, and admin access. Sparkles refuses non-loopback binds without authentication unless open-network access is explicitly enabled.

1. Configure Basic, Bearer, OIDC, or trusted proxy auth scoped by dataset, graph, or endpoint; block direct backend access behind proxies ([network exposure](USAGE.md#network-exposure), [auth](API.md#authentication-and-access-control)).
2. Enable HTTPS via rustls or terminate TLS at a locked-down proxy ([TLS](USAGE.md#tls)).
3. Set query budgets and rate limits; several default to off or high thresholds ([default-off limits](USAGE.md#limits-that-are-off-by-default)).

## Protect and recover data

Backup and spill encryption are optional; use host volume encryption for live indexes, vocabulary, and WAL. Backups cover one dataset at a time ([operational limits](operations/README.md#known-gaps)).

| Practice | Tooling | Guide |
|---|---|---|
| Backups | Incremental deduplicated filesystem or S3 repos; verify restores. | [Backup repositories](USAGE.md#backup-repositories) |
| Integrity | `sparkles check` verifies WAL checksums and commit continuity. | [Checking a database](USAGE.md#checking-a-database) |
| Upgrades | Check format versions and run migrations between compatible builds. | [Upgrading databases](USAGE.md#upgrading-databases) |

## Deep-dive guides by track

Topic guides cover the ontology workbench, MCP and GraphRAG workflows, SPARQL and reasoning engines, hybrid search, and versioned storage in depth.

| Track | Focus | Guide |
|---|---|---|
| Ontology workbench | OWL 2, SKOS, SHACL editing in `/ui/` with classification, DL Query, and branches. | [Ontology workbench](visualization/ontology-workbench.md) |
| AI and GraphRAG | Scoped MCP tools, cited agent memory, Leiden GraphRAG, verified `ask`, scratch branches. | [AI and agents](ai/README.md) |
| SPARQL and reasoning | SPARQL 1.0–1.2, Fuseki endpoints, Jena `DatasetGraph`, disk spill, RDFS/OWL reasoning. | [Querying](querying/README.md), [Reasoning](reasoning/README.md) |
| Search and spatial | BM25 text search, quantized HNSW vectors, RRF, paths, graph algorithms, GeoSPARQL 1.1. | [Search and graph analysis](search/README.md) |
| Versioning | Immutable commits, `AS OF` time travel, zero-copy branches, SSE feeds, diffs, Git sync. | [Versioning and branches](storage/versioning.md) |

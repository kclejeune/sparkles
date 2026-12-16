---
description: Run Sparkles with Docker, Kubernetes, Nix, or embedded libraries, create and query a first dataset over HTTP or in the web UI, and navigate the core guides.
---

# Getting started

Sparkles is a high-performance RDF database, OWL 2 reasoner, and ontology workbench written in Rust and shipped as a single binary. It combines traditional ontology authoring and management with modern database performance and git-like graph versioning in one cohesive toolset. Run the HTTP server when multiple clients or the web UI share a dataset, or embed a language binding when one application owns the store directory directly. Review the [design principles](FEATURES.md#design-principles) for how the components fit together, follow the [museum tutorial](examples/museum/README.md) for a guided walkthrough, or jump to the [CLI reference](USAGE.md) and [HTTP API](API.md).

> **Experimental software:** Keep source data and rebuild steps. On-disk formats and APIs can change without a migration path, and restores require a compatible build.

## Run Sparkles

One `sparkles` binary provides the Fuseki-compatible HTTP server, the `/ui/` workbench, and offline CLI tools. Choose the deployment path or embedded library that matches your environment.

### Docker Compose

The repository includes a multi-stage `Dockerfile` and a full `compose.yaml` with health checks and optional OCR and model-pull profiles. A minimal `compose.yaml` service binds the server to loopback and stores datasets in a named volume:

```yaml
services:
  sparkles:
    build: .
    command:
      - serve
      - --data
      - /data
      - --host
      - 0.0.0.0
      - --port
      - "3030"
    environment:
      # Safe only while ports bind 127.0.0.1. Remove this line and mount --auth-config before exposing the port.
      SPARKLES_ALLOW_OPEN_NETWORK: "1"
    ports:
      - "127.0.0.1:3030:3030"
    volumes:
      - sparkles-data:/data
    stop_grace_period: 30s

volumes:
  sparkles-data:
```

Build and start the container, wait for `/$/ready`, and open the web workbench at `http://localhost:3030/ui/`:

```sh
docker compose up --build -d
curl --retry 5 -fsS http://localhost:3030/$/ready
```

See the [Docker guide](USAGE.md#docker) for image variants, authentication mounts, and backup volumes.

### Kubernetes (Helm)

The Helm chart in `deploy/helm/sparkles` deploys a single-replica StatefulSet with a `ReadWriteOnce` volume, read-only root filesystem, and live configuration reload. Build and push the container image to your registry first, then install with a `values.yaml` file and an authentication Secret:

```yaml
# values.yaml
image:
  repository: registry.example.org/sparkles
  tag: "0.1.0"
persistence:
  enabled: true
  size: 20Gi
auth:
  enabled: true
  existingSecret: sparkles-auth
```

```sh
kubectl create namespace sparkles
kubectl -n sparkles create secret generic sparkles-auth --from-file=auth.toml
helm install sparkles deploy/helm/sparkles -n sparkles -f values.yaml
kubectl -n sparkles port-forward svc/sparkles 3030:3030
```

The chart refuses to render without either `auth.enabled=true` or `server.allowOpenNetwork=true`. See the [Kubernetes (Helm) guide](USAGE.md#kubernetes-helm) for Ingress, Gateway API, local models, and resource sizing.

### Nix and NixOS

Run the server directly from the flake, which bundles `sparkles`, the web UI, shell completions, and man pages:

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
```

On NixOS, import `sparkles.nixosModules.default` to run a hardened `services.sparkles` systemd service with declarative datasets and an optional nginx reverse proxy:

```nix
{
  inputs.sparkles.url = "github:kclejeune/sparkles";
  outputs = { nixpkgs, sparkles, ... }: {
    nixosConfigurations.host = nixpkgs.lib.nixosSystem {
      modules = [
        sparkles.nixosModules.default
        {
          services.sparkles = {
            enable = true;
            datasets = {
              catalog = { };
              scratch.type = "mem";
            };
            auth.configFile = "/run/secrets/sparkles-auth.toml";
            nginx = {
              enable = true;
              virtualHost = "sparql.example.org";
            };
          };
        }
      ];
    };
  };
}
```

See [Deploying on NixOS](USAGE.md#deploying-on-nixos) for TLS, model credentials, and MCP options.

### Embedded libraries and HTTP clients

Applications that own their store directory can embed the engine in process, while multi-client applications talk to a running server over HTTP. Build the language packages from source; see [Libraries and integrations](integrations/README.md#libraries-and-bindings) for build commands and runtime requirements.

**Rust** (`sparkles` embedded library, or `sparkles-client` over HTTP):

```rust
use sparkles::Dataset;

let ds = Dataset::open("mydb")?;
ds.load_file("data.ttl.gz")?;
for row in &ds.select("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10")? {
    println!("{} {} {}", row.get("s").unwrap(), row.get("p").unwrap(), row.get("o").unwrap());
}
```

**Python** (`sparkles` abi3 wheel, built with `mise run py:build`):

```python
from sparkles import Dataset

with Dataset("mydb") as ds:
    ds.load(path="data.ttl.gz")
    for row in ds.query("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10"):
        print(row["s"], row["p"], row["o"])
```

**JVM / Apache Jena** (`sparkles-jena` `DatasetGraph`, built with `mise run jvm:build`):

```java
import io.github.kclejeune.sparkles.jena.*;
import java.nio.file.Path;
import java.util.List;
import org.apache.jena.query.*;
import org.apache.jena.system.Txn;

try (DatasetGraphSparkles dsg = SparklesDatasets.open(Path.of("mydb"))) {
    Dataset ds = DatasetFactory.wrap(dsg);
    dsg.loadFiles(List.of(Path.of("data.ttl.gz")));
    Txn.executeRead(ds, () -> {
        try (QueryExecution qe = QueryExecution.dataset(ds)
                .query("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10").build()) {
            ResultSetFormatter.out(qe.execSelect());
        }
    });
}
```

**JavaScript / TypeScript** (`@sparkles-rdf/client` over HTTP, or embedded async `@sparkles-rdf/engine` in Node.js with `await Dataset.open("mydb")` and `await ds.close()`, built with `mise run node:build`):

```ts
import { SparklesClient } from "@sparkles-rdf/client";

const client = new SparklesClient("http://127.0.0.1:3030");
const catalog = client.dataset("catalog");
const rows = await catalog.select("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10");
for await (const row of rows) {
  console.log(row.get("s")?.value, row.get("p")?.value, row.get("o")?.value);
}
```

### Build from source

Building from source requires the Rust toolchain pinned in `rust-toolchain.toml` and system CA certificates on Linux. Building the optional `/ui/` web workbench requires Node.js and pnpm before compiling the server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

The release binary is written to `target/release/sparkles`. Run `sparkles help COMMAND`, `sparkles completions SHELL`, or `sparkles man` for CLI help, shell completions, and manual pages.

If the source build fails, confirm that `rustc --version` matches the channel pinned in `rust-toolchain.toml` and that Linux CA certificates are installed for crate downloads. If `sparkles serve` cannot bind `127.0.0.1:3030`, pass `--port 3031` to select another port. If a local `--loc` command reports a locked database, stop the server holding `sparkles.lock` or target the server over HTTP with `--server` and `--dataset`.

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

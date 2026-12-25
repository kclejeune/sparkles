---
description: Run a Sparkles server with Docker Compose, Kubernetes, Nix or a source build, or embed the engine as a library.
---

# Installation

One `sparkles` binary provides the Fuseki-compatible HTTP server, the `/ui/` workbench, and offline CLI tools. Choose the deployment path or embedded library that matches your environment.

## Server packages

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

See the [Docker guide](../USAGE.md#docker) for image variants, authentication mounts, and backup volumes.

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

The chart refuses to render without either `auth.enabled=true` or `server.allowOpenNetwork=true`. See the [Kubernetes (Helm) guide](../USAGE.md#kubernetes-helm) for Ingress, Gateway API, local models, and resource sizing.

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

See [Deploying on NixOS](../USAGE.md#deploying-on-nixos) for TLS, model credentials, and MCP options.

## Embedded libraries and HTTP clients

Applications that own their store directory can embed the engine in process, while multi-client applications talk to a running server over HTTP. Build the language packages from source; see [Libraries and integrations](../integrations/README.md#libraries-and-bindings) for build commands and runtime requirements.

### Rust

The `sparkles` crate embeds the engine, and `sparkles-client` calls a server over HTTP.

```rust
use sparkles::Dataset;

let ds = Dataset::open("mydb")?;
ds.load_file("data.ttl.gz")?;
for row in &ds.select("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10")? {
    println!("{} {} {}", row.get("s").unwrap(), row.get("p").unwrap(), row.get("o").unwrap());
}
```

### Python

The Python package opens a dataset inside the process. Build its abi3 wheel with
`mise run py:build`.

```python
from sparkles import Dataset

with Dataset("mydb") as ds:
    ds.load(path="data.ttl.gz")
    for row in ds.query("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10"):
        print(row["s"], row["p"], row["o"])
```

### JVM and Apache Jena

The JVM binding presents a dataset as a Jena `DatasetGraph`. Build it with
`mise run jvm:build`.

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

### JavaScript and TypeScript

Browser and Node.js code can call a server through the HTTP client. A Node.js application
can also embed the engine with `@sparkles-rdf/engine`, built by `mise run node:build`.

```ts
import { SparklesClient } from "@sparkles-rdf/client";

const client = new SparklesClient("http://127.0.0.1:3030");
const catalog = client.dataset("catalog");
const rows = await catalog.select("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 10");
for await (const row of rows) {
  console.log(row.get("s")?.value, row.get("p")?.value, row.get("o")?.value);
}
```

## Source build

Building from source requires the Rust toolchain pinned in `rust-toolchain.toml` and system CA certificates on Linux. Building the optional `/ui/` web workbench requires Node.js and pnpm before compiling the server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

The release binary is written to `target/release/sparkles`. [Set up shell completions and man
pages](../guides/developer-tooling.md#completions-and-man-pages) to look up options from the
terminal.

- **Failed build:** compare the installed Rust version with the channel in
  `rust-toolchain.toml`. On Linux, check that CA certificates are installed for crate
  downloads.
- **Port in use:** choose another port with `--port 3031`.
- **Locked database:** a running server owns its directory. Stop it, or
  [send the command to the server](../reference/cli.md#target-selection-and-ownership).

## Next steps

[Create and query a first dataset](../GETTING-STARTED.md#first-dataset-over-http-and-the-web-ui), then [secure the server](../deploy/README.md#access-control) before exposing it to a network.

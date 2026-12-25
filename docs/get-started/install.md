---
description: Run a Sparkles server with Docker Compose, Kubernetes, Nix, or a source build, or embed the engine as a library.
---

# Installation

One `sparkles` binary provides the Fuseki-compatible HTTP server, the `/ui/` workbench, and
offline CLI tools. Sparkles is experimental and built from source, so check format
compatibility before upgrading an existing store.

## Server packages

### Docker Compose

The repository includes a multi-stage `Dockerfile` and `compose.yaml` with health checks
and optional OCR and model-pull profiles. This minimal `compose.yaml` binds loopback and
persists datasets in a named volume.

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

Build and start the container, wait for `/$/ready`, and open `http://localhost:3030/ui/`.

```sh
docker compose up --build -d
curl --retry 5 -fsS http://localhost:3030/$/ready
```

See the [Docker guide](../USAGE.md#docker) for image variants, authentication mounts, and
backup volumes.

### Kubernetes (Helm)

The chart in `deploy/helm/sparkles` deploys a single-replica StatefulSet with a
`ReadWriteOnce` volume, read-only root filesystem, and live configuration reload. Push the
image to a registry first, then install with a `values.yaml` file and auth Secret.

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

The chart refuses to render unless authentication or open-network mode is explicitly set.
See [Kubernetes (Helm)](../USAGE.md#kubernetes-helm) for Ingress, Gateway API, local
models, and resource sizing.

### Nix and NixOS

Run the server directly from the flake, which bundles `sparkles`, the web UI, shell
completions, and man pages.

```sh
nix run github:kclejeune/sparkles -- serve --data ./data
```

On NixOS, import `sparkles.nixosModules.default` for a hardened `services.sparkles`
systemd service with declarative datasets and optional nginx proxy.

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

See [Deploying on NixOS](../USAGE.md#deploying-on-nixos) for TLS, model credentials, and
MCP options.

## Embedded libraries and HTTP clients

Applications that own a store directory embed the engine in process, while multi-client
services call a running server over HTTP. All packages build from this repository; see
[libraries and bindings](../integrations/README.md#libraries-and-bindings) for ownership
rules and compatibility.

| Target | Packages | Reference |
|---|---|---|
| Rust | `sparkles` (embedded), `sparkles-client` (HTTP) | [Rust bindings](../reference/bindings.md#rust-sparkles-and-sparkles-client) |
| Python | abi3 wheel for CPython 3.10+ (`sparkles`, `sparkles.aio`, `rdflib`) | [Python bindings](../reference/bindings.md#python-sparkles-sparklesaio-and-rdflib) |
| JVM / Jena | `sparkles-jena` (`DatasetGraph`) | [JVM bindings](../reference/bindings.md#jvm-sparkles-jena) |
| JS / TS | `@sparkles-rdf/engine` (Node.js), `@sparkles-rdf/client` (HTTP) | [JS/TS bindings](../reference/bindings.md#javascript-and-typescript-sparkles-rdfengine-and-sparkles-rdfclient) |

## Source build

Source builds require the Rust toolchain pinned in `rust-toolchain.toml` and system CA
certificates on Linux. The optional `/ui/` workbench requires Node.js and pnpm before
compiling the server.

```sh
git clone https://github.com/kclejeune/sparkles
cd sparkles
pnpm -C ui install && pnpm -C ui build  # optional web UI
cargo build --release -p sparkles-server
export PATH="$PWD/target/release:$PATH"
sparkles --help
```

With the optional UI build enabled, start the server and open
`http://localhost:3030/ui/datasets?demo=ops-demo` to open the **Load a demo dataset**
dialog, then click **Load demo data**.

```sh
sparkles serve --data ./data
```

Set up [shell completions and man pages](../guides/developer-tooling.md#completions-and-man-pages)
to inspect options from the terminal.

- **Failed build:** match the installed Rust channel to `rust-toolchain.toml` and verify Linux CA certificates.
- **Port in use:** pass a different port with `--port 3031`.
- **Locked database:** stop the owning server or [send the command to it](../reference/cli.md#target-selection-and-ownership).

## Next steps

Follow the [quick start](../GETTING-STARTED.md) to load a service graph, and
[configure access control](../deploy/README.md#access-control) before exposing a server to
a network.

---
description: Select between Docker, Compose, Kubernetes Helm, NixOS, Home Manager and source builds for a Sparkles deployment.
---

# Deployment options

Sparkles runs as a single-writer server process that holds an exclusive lock on its data
directory. Choose the packaging target that matches your host, update cadence and
secret-management model.

```mermaid
flowchart TD
    pkg["Docker, Helm, NixOS, or Source"] --> srv["sparkles serve (single writer)"]
    srv --> lock["Exclusive sparkles.lock + data dir"]
    srv -->|"async main stream"| rep["Optional read replicas"]
```

## Selection criteria

Match the target to how you operate servers and manage storage.

- **Docker and Compose:** best for local stacks, single-host services and CI environments
  using container volumes.
- **Kubernetes Helm:** best for clusters that already manage PersistentVolumeClaims,
  Ingress or HTTPRoute rules, and Secret objects.
- **NixOS:** best for reproducible Linux hosts managed with systemd credentials and
  declarative nginx virtual hosts.
- **Home Manager:** best for developer workstations that need the CLI, shell completions,
  man pages and agent memory hooks without running a server.
- **Source builds and release archives:** best for custom Cargo feature sets, embedded
  deployments or bare-metal Linux hosts without container runtimes.

Linux is the primary production platform. Multi-writer clustering and active-active
failover are outside Sparkles' design; scale reads horizontally with
[asynchronous replicas](replication.md).

## Container deployments

### Docker image

The default container image packages the server binary, embedded web UI and system CA
certificates under unprivileged user `10001`. Build it from the repository root, or select
the `ocr` target when document ingestion needs PDFium and ONNX Runtime.

```sh
docker build -t sparkles .
docker build --target ocr -t sparkles:ocr .
```

Nix builds equivalent OCI archives without a Docker daemon using `.#image` and
`.#image-ocr`. See [deployment reference](../reference/deployment.md#docker-and-compose) for
build arguments and feature flags.

### Docker Compose

The shipped Compose file binds host loopback on port `3030`, mounts named volumes for
data and local models, and checks `/$/ready` every 30 seconds. Its stop grace period
exceeds the server's default 20-second drain window.

```sh
docker compose up -d
docker compose --profile models-pull run --rm models-pull
```

Before publishing beyond loopback, mount an authentication file owned by user `10001`,
enable `--auth-config` and remove `SPARKLES_ALLOW_OPEN_NETWORK`.

## Orchestrated and declarative hosts

### Kubernetes Helm

The chart at `deploy/helm/sparkles` deploys a single-replica `StatefulSet` backed by a
`ReadWriteOnce` PersistentVolumeClaim, matching the single-writer lock. Chart validation
requires either authentication or explicit open-network mode, and verifies that the pod
termination grace exceeds the server shutdown grace.

```sh
helm upgrade --install sparkles deploy/helm/sparkles \
  --set image.repository=registry.example.org/sparkles \
  --set image.tag=v1.0.0 \
  --set auth.enabled=true \
  --set auth.existingSecret=sparkles-auth
```

Hardened pod defaults run non-root with a read-only root filesystem and dropped Linux
capabilities. See [Kubernetes chart values](../reference/deployment.md#kubernetes-helm)
for probes, model delivery and Ingress settings.

### NixOS and Home Manager

The NixOS module configures `services.sparkles` under systemd, stores data in
`/var/lib/sparkles`, integrates with external secret managers through `LoadCredential`,
and validates generated settings at build time. The Home Manager module installs the CLI,
completions, man pages and user configuration without storing login credentials.

See [NixOS options](../reference/deployment.md#nixos-servicessparkles) and
[Home Manager options](../reference/deployment.md#home-manager-programssparkles) for full
attribute lists, and [Deploying on NixOS](../USAGE.md#deploying-on-nixos) for credential
examples.

## Source builds and release artifacts

Server release archives bundle the CLI, embedded UI, man pages, completions, OpenAPI
contract and license notices, accompanied by a Sigstore signature bundle. When building
from source, compile the single binary with the features your deployment needs, such as
`backup`, `otel` or `pdf-ocr`. See [building from source](../DEVELOPMENT.md#building-from-source)
and [server artifact candidates](../DEVELOPMENT.md#server-artifact-candidates).

## Next steps

- [Configuration](configure.md) covers layered server and dataset settings.
- [Access control](access-control.md) covers authentication and grants before exposure.

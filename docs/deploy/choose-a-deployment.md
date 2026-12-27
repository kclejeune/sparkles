---
description: Select between Docker, Compose, Kubernetes Helm, NixOS, Home Manager and source builds for a Sparkles deployment.
---

# Deployment options

Sparkles runs as a single-writer process holding an exclusive lock on its data directory.
Pick the packaging target that matches your host, update cadence and secret manager.

```mermaid
flowchart TD
    pkg["Docker, Helm, NixOS or source"] --> srv["sparkles serve (single writer)"]
    srv --> lock["Exclusive sparkles.lock + data dir"]
    srv -->|"async main stream"| rep["Optional read replicas"]
```

## Selection criteria

- **Docker and Compose:** local stacks, single-host services and CI with container volumes.
- **Kubernetes Helm:** clusters managing `PersistentVolumeClaim`, Ingress or `HTTPRoute` and
  `Secret` objects.
- **NixOS:** reproducible Linux hosts with systemd credentials and declarative nginx.
- **Home Manager:** developer workstations needing the CLI, completions, man pages and
  agent memory hooks without a server.
- **Source builds and archives:** custom Cargo features, embedded apps or bare-metal hosts
  without containers.

Linux is the primary production platform. Multi-writer clustering and active-active
failover are outside Sparkles' design; scale reads with
[asynchronous replicas](replication.md).

## Container deployments

### Docker image

The default image packages the server, embedded UI and CA certificates under unprivileged
user `10001`. Select the `ocr` target when document ingestion needs PDFium and ONNX
Runtime.

```sh
docker build -t sparkles .
docker build --target ocr -t sparkles:ocr .
```

Images build on Debian 13 by default, and `--build-arg DEBIAN_RELEASE=bookworm` selects
Debian 12. Nix builds equivalent images without Docker:

```sh
nix build .#image        # or .#image-ocr
./result | docker load
```

See [Nix images and binaries](../USAGE.md#nix-images-and-binaries) and the
[Docker and Compose reference](../reference/deployment.md#docker-and-compose).

### Docker Compose

The shipped Compose file binds loopback port `3030`, mounts named volumes for data and
models, checks `/$/ready` every 30 seconds and sets a stop grace longer than the 20-second
default drain window.

```sh
docker compose up -d
docker compose --profile models-pull run --rm models-pull
```

Before exposing beyond loopback, mount an auth file owned by user `10001`, pass
`--auth-config` and remove `SPARKLES_ALLOW_OPEN_NETWORK`.

## Orchestrated and declarative hosts

### Kubernetes Helm

`deploy/helm/sparkles` deploys a single-replica `StatefulSet` with a `ReadWriteOnce`
claim matching the writer lock. Chart validation requires authentication or explicit
open-network mode, plus a pod termination grace exceeding server shutdown grace.

```sh
helm upgrade --install sparkles deploy/helm/sparkles \
  --set image.repository=registry.example.org/sparkles \
  --set image.tag=v1.0.0 \
  --set auth.enabled=true \
  --set auth.existingSecret=sparkles-auth
```

Pods default to non-root, read-only root filesystem and dropped Linux capabilities. See
[Helm values](../reference/deployment.md#kubernetes-helm).

### NixOS and Home Manager

The NixOS module configures `services.sparkles` under systemd with data in
`/var/lib/sparkles`, `LoadCredential` secrets and build-time settings validation. Home
Manager installs the CLI, completions, man pages and user config without login
credentials. See [NixOS options](../reference/deployment.md#nixos-servicessparkles),
[Home Manager options](../reference/deployment.md#home-manager-programssparkles) and
[Deploying on NixOS](../USAGE.md#deploying-on-nixos).

## Source builds and release artifacts

Release archives ship four Linux builds (glibc and static musl on x86_64 and arm64),
Apple silicon macOS and Windows x64, bundling the CLI, UI, man pages, completions,
OpenAPI spec and license notices. Each release publishes checksums and its Sigstore
signature separately in `SHA256SUMS.sigstore.json`, not inside the archives. Source
builds select features such as `backup`, `otel` or `pdf-ocr`. See
[building from source](../DEVELOPMENT.md#building-from-source) and
[server artifact candidates](../DEVELOPMENT.md#server-artifact-candidates).

## Next steps

- [Configuration](configure.md) layers server and dataset settings.
- [Access control](access-control.md) sets authentication and grants before exposure.

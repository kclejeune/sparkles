---
description: Select between embedded libraries, standalone binaries, Docker Compose, Kubernetes Helm, NixOS, and Home Manager for Sparkles.
---

# Deployment options

Every persistent Sparkles server runs as one writer process holding an exclusive
`sparkles.lock` on its data directory. Multi-writer clustering and automatic failover are
outside Sparkles' design, so scale read throughput with
[asynchronous read replicas](backup-and-replication.md#replication) and pick the packaging
target that matches your host and secret manager.

| Target | Environment | Storage and secrets | Constraint |
|---|---|---|---|
| Embedded library | In-process Rust, Python, Node, or JVM apps | Local directory in app process | No HTTP server; single writer per directory |
| Standalone binary | Bare-metal Linux, macOS, or Windows CLI | Host filesystem and systemd files | Manual service supervision and updates |
| Docker and Compose | Single-host services and CI stacks | Named volumes and read-only mounts | Mount auth files owned by UID `10001` |
| Kubernetes Helm | Cluster deployments with Ingress or Gateway | Single-replica `StatefulSet` and `ReadWriteOnce` PVC | One pod per data claim; chart validates auth |
| NixOS and Home Manager | Declarative Linux servers and workstations | `/var/lib/sparkles` and systemd `LoadCredential` | Home Manager runs no background service |

Linux is the primary production platform. For language library setup, see
[Libraries](../reference/libraries/README.md).

## Containers and Compose

### Docker images

The default container image builds on Debian 13 (`trixie`) and packages the server,
embedded Web UI, and CA certificates under unprivileged user `10001`. Select the `ocr`
target when document ingestion needs PDFium and ONNX Runtime, or override
`DEBIAN_RELEASE=bookworm` for Debian 12.

```sh
docker build -t sparkles .
docker build --target ocr -t sparkles:ocr .
```

Nix builds equivalent OCI archives without a Docker daemon:

```sh
nix build .#image
./result | docker load
```

Use `.#image-ocr` to build the OCR variant through Nix.

### Docker Compose

The repository `compose.yaml` binds port `3030` on host loopback, persists datasets in the
`sparkles-data` volume, checks readiness every 30 seconds, and gives containers a
30-second stop grace period longer than the 20-second default drain window.

```sh
docker compose up -d
docker compose --profile models-pull run --rm models-pull
```

The default Compose stack sets `SPARKLES_ALLOW_OPEN_NETWORK=1` solely because its port
mapping stays private on loopback. Before publishing a container past loopback, mount an
auth file readable by UID 10001, pass `--auth-config`, and remove that environment
variable.

Never run the default service and the OCR service against the same data volume at once,
because both processes contend for `sparkles.lock`.

## Kubernetes Helm

The chart in `deploy/helm/sparkles` deploys a single-replica `StatefulSet` backed by a
ReadWriteOnce PersistentVolumeClaim so the cluster never attaches one data directory to
two writer pods at once.

Chart validation requires either authentication or `server.allowOpenNetwork=true`, and
requires `terminationGracePeriodSeconds` (default 40) to exceed `server.shutdownGrace`
(default 20).

```sh
helm upgrade --install sparkles deploy/helm/sparkles \
  --set image.repository=ghcr.io/kclejeune/sparkles \
  --set image.tag=v1.0.0 \
  --set auth.enabled=true \
  --set auth.existingSecret=sparkles-auth
```

Pods default to non-root UID 10001, a read-only root filesystem, dropped Linux
capabilities, and no mounted Kubernetes API token. Enable `ocr.enabled=true` with a model
claim or image volume for scanned PDFs, and choose local embedding delivery through
`models.delivery` (direct download, init-container pull, or OCI image volumes). The chart
also wires Ingress or Gateway API HTTPRoute hosts straight into `--public-host`.

## Kubernetes with Kustomize

The [Kustomize base and overlays](../../deploy/README.md#kustomize) use the
same image, probes and storage layout as Helm. The base requires an auth
Secret. The production overlay also requires a sealing key ring. The
development overlay uses ephemeral storage and allows unauthenticated access.

## NixOS, Home Manager, and release archives

### Declarative Nix modules

The NixOS module `services.sparkles` runs Sparkles under systemd with data in
`/var/lib/sparkles`, hardened service isolation, systemd `LoadCredential` secret delivery,
and optional nginx reverse-proxy wiring. At build time, Nix checks declared settings with
`sparkles settings check` so invalid values fail before deployment.

The Home Manager module `programs.sparkles` installs the CLI, shell completions, man
pages, and workstation configuration without running a background server or storing login
credentials.

### Release archives and source builds

Release archives ship four Linux builds (glibc and static musl for x86_64 and arm64), Apple
silicon macOS, and Windows x64. Each archive bundles the `sparkles` binary, embedded Web
UI, shell completions, man pages, OpenAPI specs, and license notices. Checksums and
Sigstore signatures publish separately in `SHA256SUMS.sigstore.json` outside the archives.

Build from source when toggling Cargo features such as `backup`, `otel`, `pdf-ocr`, or
`embed-local`; see [Install](../get-started/install.md).

## Reference

- **Flags and packaging values:** [Config, flags, and environment](../reference/configuration.md)
  lists all Docker, Compose, Helm, and NixOS options.
- **Settings and capacity:** [Configuration and sizing](configure.md) covers layered
  settings, sealed secrets, and memory profiles.
- **Network hardening:** [Access control and security](access-control.md) configures
  authentication, TLS, and outbound rules before exposing a listener.

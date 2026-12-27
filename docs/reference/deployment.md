---
description: Deployment reference for sparkles serve options, Docker images and Compose profiles, Kubernetes Helm values and probes, NixOS services.sparkles, and Home Manager programs.sparkles.
---

# Server and deployment reference

Sparkles runs as a single-writer server on local disk (`sparkles serve`), with Linux as
the primary production platform. One process holds `sparkles.lock` per data directory,
and read replicas follow asynchronously. Operational procedures live in the
[operations guide](../operations/README.md) and
[running the server](../USAGE.md#running-the-server).

```mermaid
flowchart TD
    pkg["Docker, Helm, NixOS, or source build"] --> proc["Single sparkles serve writer"]
    proc --> lock["Exclusive sparkles.lock"]
    lock --> data["Persistent data directory"]
    proc -->|"async commit stream"| rep["Optional read replicas"]
```

Every packaging target runs one writer holding `sparkles.lock` per data directory, with
optional read replicas following the commit stream asynchronously.

## `sparkles serve` network, TLS, auth, and limits

The server binds `127.0.0.1:3030` by default and refuses non-loopback addresses without
`--auth-config` unless `--allow-open-network` (`SPARKLES_ALLOW_OPEN_NETWORK=1`) is set.

### Network, TLS, authentication, and proxies

| Option | Default | Behaviour |
|---|---|---|
| `--data DIR` | `./data` | Data directory for registry, persistent stores and sealed state. |
| `--host ADDR`, `--port N` | `127.0.0.1`, `3030` | TCP listener (`--port 0` picks an ephemeral port). |
| `--unix-socket PATH` | unset | Unix domain socket for local reverse proxies. |
| `--auth-config FILE` | unset (open) | TOML auth and RBAC; reloads on SIGHUP or `--watch-config`. |
| `--allow-open-network` | off | Allows non-loopback bind without auth (logs warning). |
| `--public-host NAME` | none | Repeatable `Host` allowlist for open servers (`421` otherwise). |
| `--tls-cert FILE`, `--tls-key FILE` | unset | PEM HTTPS certificate and key; hot-reloaded. |
| `--tls-profile PROFILE` | `hybrid` | TLS 1.3 with post-quantum hybrids; `legacy` adds TLS 1.2 ([profiles](../USAGE.md#tls-profiles)). |
| `--tls-client-ca FILE`, `--tls-client-auth MODE` | unset, `optional` | Verifies [client certificates](../USAGE.md#client-certificates); `required` refuses clients without one. |
| `--tls-client-crl PATH`, `--tls-client-crl-mode MODE` | none, `require` | Repeatable CRL file or directory; hot-reloaded. When set, a missing or expired CRL fails closed unless `best-effort`. |
| `--tls-client-min-rsa-bits N` | `3072` | Smallest RSA key in a client certificate chain (minimum `2048`). |
| `--hsts-max-age SECS` | off | Sends `Strict-Transport-Security` on every response of the `--tls-cert` listener. |
| `--max-connections N`, `--max-connections-per-peer N` | `4096`, `256` | Open connections in total and per address; loopback and trusted proxies are outside the second. |
| `--http-header-timeout S`, `--http-idle-timeout S` | `75`, `75` | Close connections with unfinished request headers or without a request in flight. |
| `--http-max-headers N`, `--http-max-header-kb N` | `100`, `408` | Header limits of a request (`431` on HTTP/1). |
| `--http2-max-streams N`, `--http2-ping-interval S` | `200`, `30` | Concurrent requests per HTTP/2 connection, and the pings that find dead peers. |
| `--cors-origin ORIGIN` | none | Repeatable browser origin; open servers refuse cross-origin writes (`403`). |
| `--rate-limit SPEC`, `--rate-limit-config FILE` | off (`preauth=30/min,burst=60` with auth) | Per-client rate and concurrency caps (`query=100/s,burst=200,concurrency=64`). |
| `--rate-limit-trusted-proxy CIDR`, `--rate-limit-trusted-proxy-header H` | none, `x-forwarded-for` | Trusts client IP headers and `X-Forwarded-Proto` only from listed CIDRs or `unix`. |
| `--watch-config[=BOOL]` | on (Unix with reloadable files) | Polls config every 2 s (`SPARKLES_WATCH_CONFIG=0` disables). |
| `--shutdown-grace S` | `20` | Drain window on SIGTERM/SIGINT before cancelling requests. |

### Deadlines, memory, spill, and size limits

Several defaults are `0` (unlimited) for local development; set them explicitly for
untrusted callers.

| Option | Default | Behaviour |
|---|---|---|
| `--timeout S`, `--update-timeout S`, `--max-timeout S` | `60`, `0`, `1800` | Default query, update (`0` = none) and max requested timeouts. |
| `--stream-idle-timeout S`, `--stream-transfer-timeout S` | `60`, unset | Idle and total deadlines for request bodies and streamed responses. |
| `--query-memory-mb N`, `--total-query-memory-mb N` | host-scaled (max `8192`, `small`: `1024`), half remaining RAM (`small`: `2048`) | Per-query budget and shared admission pool (`--query-admission-wait 2` s). |
| `--spill on\|encrypted\|off`, `--spill-dir DIR` | `on`, `<data>/.spill` | Disk spill mode/dir (`--spill-max-mb` quarter free, max `65536`; `--query-spill-mb 16384`). |
| `--max-result-mb N`, `--max-export-mb N` | `1024`, `0` | Response ceilings for queries, and for Graph Store and projection exports. |
| `--max-rows N`, `--max-rows-produced N` | `200000000`, `0` | Max intermediate rows and optional total operator rows. |
| `--max-query-body-mb`, `--max-update-body-mb`, `--max-admin-body-mb`, `--max-upload-mb` | `16`, `256`, `16`, `4096` | Body limits in MiB (`/$/auth/*` 64 KiB; `--max-decompressed-mb 65536`). |
| `--min-free-disk-mb N`, `--max-mem-dataset-mb N`, `--max-dataset-mb N` | `1024`, 25% RAM (`64..=4096`), `0` | Free-disk reserve, in-memory cap and per-dataset quota (`507`). |
| `--max-tasks N`, `--max-clones N`, `--backup-max-tasks N` | CPU-scaled (`2..=8`), `1..=4`, `1..=4` | Background maintenance, clone and backup concurrency caps. |
| `--outbound-timeout S`, `--outbound-max-mb N`, `--no-service`, `--outbound-allow HOST` | `60`, `32`, off, none | Outbound `SERVICE`/`LOAD` policy (`--outbound-allow-private` allows private IPs; aggregate `128` MiB). |

The `http` memory report tracks queued requests, decoder output, body buffers and encoded
responses separately, each capped at one sixteenth of available memory (`4 MiB` to
`256 MiB`). Full queues read remaining frames directly, disconnected parsers keep decoded
reservations, and uploads spill under disk quotas. Single buffers over the cap return
`413`; pre-response contention returns `503`. After first bytes, serializers wait up to
the idle timeout and release execution slots while keeping encoded frames and connection
permits. The input of Bolt connections has an allowance of its own with the same bounds.

Flags for `--read-only`, `--metrics-addr`, `--metrics-fuseki-names`, `--otel`,
`--load-dir`, `--git-sync-root`, `--backup-config`, `--segment-tier-config`, `--mcp`,
`--bolt-bind` and inference caps are listed in [serve options](../USAGE.md#serve-options).

## Docker and Compose

The root `Dockerfile` ships Debian 13 (`trixie-slim`) with `sparkles`, embedded UI and system
CAs running as unprivileged uid/gid `10001` (`sparkles`).

### Image targets and build arguments

| Target or builder | Command | Contents and notes |
|---|---|---|
| Default Docker image | `docker build -t sparkles .` | Release `sparkles-server` (~185 MB); keeps backtrace symbols. |
| OCR Docker image | `docker build --target ocr -t sparkles:ocr .` | Adds `pdf-ocr` plus SHA-256-verified PDFium and ONNX Runtime (`PDFIUM_LIB_PATH`, `ORT_DYLIB_PATH`). |
| Debian 12 image | `docker build --build-arg DEBIAN_RELEASE=bookworm -t sparkles:bookworm .` | Builds either target on Debian 12 in place of Debian 13. |
| Nix OCI images | `nix build .#image` / `nix build .#image-ocr` | `./result` streams the image to `docker load` or `skopeo`; health checks call `sparkles ping`. |
| Nix binaries | `nix build .#sparkles` / `nix build .#sparkles-cli` | `result/bin/sparkles` with and without the UI. |

Build arguments are `FEATURES`, `NO_DEFAULT_FEATURES=1`, `KEEP_DEBUGINFO=1`, `BUILD_JOBS`
and `DEBIAN_RELEASE`, which is `trixie` or `bookworm`. See
[Images and variants](../USAGE.md#images-and-variants) and
[Nix images and binaries](../USAGE.md#nix-images-and-binaries).

### Compose services and profiles

`compose.yaml` binds `127.0.0.1:${SPARKLES_PORT:-3030}:3030`, mounts
`sparkles-data:/data` and `sparkles-models:/models:ro`, sets `stop_grace_period: 30s`
(above `--shutdown-grace 20`), and probes `GET /$/ready` every 30 s (5 m start period).

| Service | Profile | Purpose |
|---|---|---|
| `sparkles` | default | Standard server with `SPARKLES_ALLOW_OPEN_NETWORK=1` on loopback only. |
| `sparkles-ocr` | `ocr` | OCR image with `./ocr-models:/ocr-models:ro`; stop `sparkles` first (shared volume). |
| `models-pull` | `models-pull` | One-shot `sparkles models pull` into `sparkles-models`. |

Compose environment variables are `SPARKLES_PORT` (`3030`), `RUST_LOG`,
`SPARKLES_LOG_FORMAT` (`text`/`json`), `SPARKLES_BUILD_JOBS` and `SPARKLES_FEATURES`.
Before external exposure, mount `./auth.toml:/etc/sparkles/auth.toml:ro` (uid `10001`,
mode `0600`), pass `--auth-config /etc/sparkles/auth.toml` and remove
`SPARKLES_ALLOW_OPEN_NETWORK` ([Docker](../USAGE.md#docker)).

## Kubernetes (Helm)

`deploy/helm/sparkles` deploys a single-replica `StatefulSet` with a `ReadWriteOnce` PVC.
Upgrades stop the existing pod before starting its replacement.

### Core chart values

| Value key | Default | Purpose |
|---|---|---|
| `image.repository`, `image.tag`, `image.pullPolicy` | `sparkles`, `""` (`appVersion`), `IfNotPresent` | Image reference (build and push your own). |
| `server.port`, `server.logFormat`, `server.logLevel` | `3030`, `json`, `""` | Listener port, log format and `RUST_LOG`. |
| `server.shutdownGrace`, `terminationGracePeriodSeconds` | `20`, `40` | Requires `terminationGracePeriodSeconds > server.shutdownGrace`. |
| `server.allowOpenNetwork`, `server.publicHosts`, `server.clusterDomain` | `false`, `[]`, `cluster.local` | Requires `allowOpenNetwork: true` or `auth.enabled: true`. |
| `server.watchConfig`, `restartOnConfigChange` | `true`, `false` | Live reload via `--watch-config` or checksum rollout. |
| `auth.enabled`, `auth.config`, `auth.existingSecret`, `auth.existingConfigMap` | `false`, `""`, `""`, `""` | Configures `--auth-config` (inline renders a Secret). |
| `backup.enabled`, `backup.config`, `backup.existingSecret`, `backup.existingConfigMap` | `false`, `""`, `""`, `""` | Configures `--backup-config`. |
| `settings`, `rateLimits` | `{}`, `{}` | ConfigMap JSON for `--settings` and `--rate-limit-config`. |
| `models.config`, `models.secrets`, `models.delivery`, `models.manifest` | `{}`, `{}`, `none`, `{models: []}` | Providers, Secret API keys and local delivery (`none`, `download`, `pull`, `image`, `imageCopy`). |
| `ocr.enabled`, `ocr.models.*` | `false`, `/ocr-models` | Switches to `-ocr` image; mounts PP-OCR models. |
| `persistence.enabled`, `persistence.size`, `persistence.accessModes`, `persistence.retentionPolicy` | `true`, `20Gi`, `[ReadWriteOnce]`, `Retain` | PVC for `/data` (disabling uses `emptyDir`). |
| `service`, `ingress`, `httpRoute`, `podDisruptionBudget` | `ClusterIP:3030`, disabled | Exposure and eviction policy (avoid `maxUnavailable: 0` on single replica). |
| `resources`, `tmp` | `500m`/`1Gi` req, `4Gi` limit | CPU/memory budgets and `/tmp` emptyDir for spools. |

The chart enforces a hardened security context with `runAsNonRoot: true`, uid/gid
`10001`, `readOnlyRootFilesystem: true`, `allowPrivilegeEscalation: false`,
`capabilities.drop: [ALL]` and `automountServiceAccountToken: false`.

### Health probes

| Probe | Endpoint | Default timing | Role |
|---|---|---|---|
| `probes.startup` | `GET /$/ping` | `periodSeconds: 5`, `failureThreshold: 360`, `timeoutSeconds: 4` | Waits for listener without restarting slow opens. |
| `probes.readiness` | `GET /$/ready` | `periodSeconds: 10`, `failureThreshold: 3`, `timeoutSeconds: 4` | Gates traffic (`--ready-ignore-failed` tolerates failed dataset). |
| `probes.liveness` | `GET /$/ping` | `periodSeconds: 30`, `failureThreshold: 4`, `timeoutSeconds: 5` | Restarts only when process stops responding. |

Set `probes.scheme: HTTPS` with `--tls-cert` ([Helm](../USAGE.md#kubernetes-helm)).

## NixOS (`services.sparkles`)

`nixosModules.default` defines `services.sparkles` as a hardened systemd unit storing
state in `/var/lib/sparkles`.

| Option | Default or example | Behaviour |
|---|---|---|
| `enable`, `installCli` | `false`, `true` | Enables service and installs `sparkles` on PATH. |
| `listenAddress`, `port`, `openFirewall`, `unixSocket` | `127.0.0.1`, `3030`, `false`, `null` | Non-loopback bind asserts `auth.configFile` or `allowOpenNetwork = true`. |
| `datasets.<name>` | `{}` | Declares persistent, `mem` or `path` datasets (`409 declared-dataset` on delete). |
| `auth.configFile`, `tls.certFile`, `tls.keyFile` | `null` | External secret paths reloaded via SIGHUP. |
| `nginx.enable`, `nginx.virtualHost`, `nginx.clientMaxBodySize` | `false`, required, `"4g"` | Streaming nginx vhost, `--public-host` and trusted `X-Forwarded-For`. |
| `queryTimeout`, `resultCacheMb`, `readOnly`, `allowService`, `unionDefaultGraph` | `60`, `512`, `false`, `true`, `false` | Core tuning flags; `extraArgs` passes any other flag. |
| `loadDir`, `maxTasks`, `maxClones`, `shutdownGrace` | `null`, defaults, `20` | `LOAD <file:...>` root, caps and `TimeoutStopSec = shutdownGrace + 15`. |
| `backup.configFile`, `backup.fsRoots`, `backup.maxTasks` | `null`, `[]`, default | `--backup-config` and writable local repo roots. |
| `secretsKeyFile` | `null` | Passes sealing key via systemd `LoadCredential`. |
| `models.settings`, `models.configFile`, `models.secrets.<name>`, `models.dir`, `models.download` | `null`, `"off"` | Declares `/etc/sparkles/models.json`, secrets and Nix-built model stores. |
| `settings.defaults`, `settings.datasets.<name>`, `settings.server.locked` | `{}` | Generates `/etc/sparkles/settings.json`, checked at build time. |
| `compaction.auto.enable`, `compaction.auto.maxRunning` | `true`, `null` | Global auto-compaction toggle and concurrency. |
| `mcp.enable`, `mcp.allowUpdate`, `mcp.datasets` | `false`, `false`, `[]` | Enables `/$/mcp` and restricts datasets. |
| `metrics.fusekiNames`, `metrics.listenAddress` | `false`, `null` | Fuseki metric names and optional dedicated listener. |

See [Deploying on NixOS](../USAGE.md#deploying-on-nixos) for SOPS/agenix and
`LoadCredential` patterns.

## Home Manager (`programs.sparkles`)

`homeModules.default` installs the CLI and declarative user config without a
`home-manager` flake input.

| Option | Target file | Behaviour |
|---|---|---|
| `enable` | user profile | Installs `sparkles`, completions and man pages. |
| `server` | `memory.toml`, Codex MCP | Default remote URL for `memory` and Codex MCP. |
| `memory.server`, `memory.dataset`, `memory.settings` | `$XDG_CONFIG_HOME/sparkles/memory.toml` | `skip-projects`, `transcripts`, `redact`, `claude-dir`, `codex-dir`. |
| `memory.hooks.harnesses`, `memory.hooks.briefOnly`, `memory.hooks.transcripts` | agent config (`claude-code`, `codex`) | Memory hooks, extraction skill and Codex MCP entry. |
| `backup.settings` | `$XDG_CONFIG_HOME/sparkles/backup.toml` | Read-only Nix-store repo config (secret refs only). |
| `fmt.settings` | `~/.sparklesfmt.toml` | User formatter and `[lint]` defaults. |

`credentials.toml` is never managed declaratively; run `sparkles auth login` or set
`SPARKLES_TOKEN` ([Home Manager](../USAGE.md#home-manager)).

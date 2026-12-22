---
description: Deployment reference for sparkles serve options, Docker images and Compose profiles, Kubernetes Helm values and probes, NixOS services.sparkles, and Home Manager programs.sparkles.
---

# Server and deployment reference

Sparkles runs as a single-writer server on local disk (`sparkles serve`), with Linux as
the primary production platform. Persistent databases hold `sparkles.lock`, so only one
server process may open a data directory at a time. This chapter summarizes `serve`
runtime options alongside the repository's Docker, Kubernetes Helm, NixOS, and Home
Manager deployment configurations.

For step-by-step operational procedures and recovery drills, see the
[operations guide](../operations/README.md) and the
[complete CLI and usage manual](../USAGE.md#running-the-server).

## `sparkles serve` network, TLS, auth, and limits

`sparkles serve` listens on `127.0.0.1:3030` by default and refuses to bind to a
non-loopback address without `--auth-config` unless `--allow-open-network` (or
`SPARKLES_ALLOW_OPEN_NETWORK=1`) is explicitly passed.

### Network, TLS, authentication, and proxies

| Option | Default | Behaviour |
|---|---|---|
| `--data DIR` | `./data` | Server data directory holding the dataset registry, persistent databases, and sealed state. |
| `--host ADDR`, `--port N` | `127.0.0.1`, `3030` | TCP listener (`--port 0` lets the OS choose an ephemeral port). |
| `--unix-socket PATH` | unset | Listens on a Unix domain socket instead of TCP, suitable behind a local reverse proxy. |
| `--auth-config FILE` | unset (open) | Enables authentication and per-dataset RBAC from TOML; reloaded on SIGHUP or `--watch-config`. |
| `--allow-open-network` | off | Allows binding a non-loopback address without `--auth-config` and logs a warning. |
| `--public-host NAME` | none | Repeatable public hostname accepted by the open-server host check (unrecognized `Host` returns `421`). |
| `--tls-cert FILE`, `--tls-key FILE` | unset | Serves HTTPS directly with PEM certificate chain and key; auto-reloaded on SIGHUP and file changes. |
| `--cors-origin ORIGIN` | none | Repeatable allowed browser origin. Open servers refuse cross-origin writes (`403`) by default. |
| `--rate-limit SPEC`, `--rate-limit-config FILE` | off (`preauth=30/min,burst=60` with auth) | Per-client rate and concurrency limits (for example `query=100/s,burst=200,concurrency=64`). |
| `--rate-limit-trusted-proxy CIDR`, `--rate-limit-trusted-proxy-header H` | none, `x-forwarded-for` | Trusts client IP headers (`x-forwarded-for` or `forwarded`) only from listed proxy CIDRs or `unix`. |
| `--watch-config[=BOOL]` | on (Unix with reloadable files) | Polls reloadable config files every two seconds (disable with `--watch-config=false` or `SPARKLES_WATCH_CONFIG=0`). |
| `--shutdown-grace S` | `20` | Seconds allowed for active requests to drain on SIGTERM or SIGINT before cancellation. |

### Deadlines, memory, spill, and size limits

Several limits default to `0` (unlimited) for local development. Set them explicitly on
deployments reachable by untrusted callers.

| Option | Default | Behaviour |
|---|---|---|
| `--timeout S`, `--update-timeout S`, `--max-timeout S` | `60`, `0`, `1800` | Default query timeout, default update timeout (`0` = none), and per-request `timeout=` ceiling. |
| `--stream-idle-timeout S`, `--stream-transfer-timeout S` | `60`, unset | The idle timeout and optional total deadline apply to incoming request bodies and streamed responses. |
| `--query-memory-mb N`, `--total-query-memory-mb N` | host-scaled (capped at `8192`, `small`: `1024`), half the memory left after caches (capped at `2048` on `small`) | Per-query intermediate budget and shared query/update admission pool (`--query-admission-wait` defaults to `2` s). |
| `--spill on\|encrypted\|off`, `--spill-dir DIR` | `on`, `<data>/.spill` | Disk spill mode and directory; `--spill-max-mb` caps shared disk (quarter of free space, max `65536` MiB) and `--query-spill-mb` defaults to `16384`. |
| `--max-result-mb N`, `--max-export-mb N` | `1024`, `0` | Response body ceilings for SPARQL queries and Graph Store exports. |
| `--max-rows N`, `--max-rows-produced N` | `200000000`, `0` | Maximum intermediate rows and optional total operator rows per query. |
| `--max-query-body-mb`, `--max-update-body-mb`, `--max-admin-body-mb`, `--max-upload-mb` | `16`, `256`, `16`, `4096` | Request body limits in MiB (`/$/auth/*` is fixed at 64 KiB; `--max-decompressed-mb` defaults to `65536`). |
| `--min-free-disk-mb N`, `--max-mem-dataset-mb N`, `--max-dataset-mb N` | `1024`, host-scaled (25% RAM, `64..=4096`), `0` | Free-disk reserve, in-memory dataset cap, and persistent per-dataset storage quota (`507` on breach). |
| `--max-tasks N`, `--max-clones N`, `--backup-max-tasks N` | CPU-scaled (`2..=8`), `1..=4`, `1..=4` | Concurrency caps for background maintenance, clones, and backup tasks. |
| `--outbound-timeout S`, `--outbound-max-mb N`, `--no-service`, `--outbound-allow HOST` | `60`, `32`, off, none | Outbound `SERVICE` and `LOAD` controls (`serve` blocks private addresses unless `--outbound-allow-private` is set; per-request aggregate defaults to `128` MiB). |

The memory report separates queued requests, decoder output, body buffers and
encoded responses under `http`. Each class has its own allowance of
one sixteenth of available memory, bounded between 16 MiB and 256 MiB.
When the queue fills, handlers read the remaining frames directly. A SPARQL
parser keeps its decoded body reservation if the client disconnects. Uploads
can spill to disk subject to disk quotas. A request that requires a single
buffer larger than the allowance receives HTTP 413. Temporary contention
before a response starts can return HTTP 503. After the first bytes, the
serializer waits for credit up to the idle timeout. A stalled result keeps
its encoded frames and connection permit while releasing its execution slot.

Additional flags configure `--read-only`, `--metrics-addr`, `--metrics-fuseki-names`,
`--otel`, `--load-dir`, `--git-sync-root`, `--backup-config`, `--mcp`, and inference
caps. See [serve options](../USAGE.md#serve-options) for the full table.

## Docker and Compose

The root `Dockerfile` builds a Debian bookworm-slim runtime image containing the
`sparkles` binary, embedded web UI, and system CA certificates, running as unprivileged
uid/gid `10001` (`sparkles`).

### Image targets and build arguments

| Target or builder | Command | Contents and notes |
|---|---|---|
| Default Docker image | `docker build -t sparkles .` | Standard `sparkles-server` release build (~185 MB); strips line tables while keeping backtrace symbols. |
| OCR Docker image | `docker build --target ocr -t sparkles:ocr .` | Adds `pdf-ocr` feature plus SHA-256-verified PDFium and ONNX Runtime in `/usr/local/lib/sparkles` (`PDFIUM_LIB_PATH`, `ORT_DYLIB_PATH`). |
| Nix OCI images | `nix build .#image` / `nix build .#image-ocr` | Streams an OCI archive for `docker load` or `skopeo` without Docker. Uses `sparkles ping` directly for health checks. |

Build arguments include `FEATURES` (additional Cargo features beyond defaults),
`NO_DEFAULT_FEATURES=1`, `KEEP_DEBUGINFO=1`, and `BUILD_JOBS`.

### Compose services and profiles

`compose.yaml` binds `127.0.0.1:${SPARKLES_PORT:-3030}:3030`, mounts `sparkles-data:/data`
and `sparkles-models:/models:ro`, sets `stop_grace_period: 30s` (exceeding
`--shutdown-grace 20`), and probes `GET /$/ready` via `sparkles-healthcheck` every 30 s
(with a 5 m start period).

| Service | Profile | Purpose |
|---|---|---|
| `sparkles` | default | Runs the standard server with `SPARKLES_ALLOW_OPEN_NETWORK=1` on host loopback only. |
| `sparkles-ocr` | `ocr` | Runs the OCR image mounting `./ocr-models:/ocr-models:ro`. Stop `sparkles` before starting because both share `sparkles-data`. |
| `models-pull` | `models-pull` | One-shot `sparkles models pull --manifest /config/models-manifest.json --dir /models` into `sparkles-models`. |

Compose environment variables: `SPARKLES_PORT` (`3030`), `RUST_LOG`,
`SPARKLES_LOG_FORMAT` (`text` or `json`), `SPARKLES_BUILD_JOBS`, and `SPARKLES_FEATURES`.
Before publishing beyond `127.0.0.1`, mount `./auth.toml:/etc/sparkles/auth.toml:ro`
(owned by uid `10001`, mode `0600`), pass `--auth-config /etc/sparkles/auth.toml`, and
remove `SPARKLES_ALLOW_OPEN_NETWORK`. See [Docker](../USAGE.md#docker).

## Kubernetes (Helm)

The chart at `deploy/helm/sparkles` deploys Sparkles as a single-replica `StatefulSet`
with a `ReadWriteOnce` PersistentVolumeClaim, matching Sparkles' single-writer storage
model. Upgrades terminate the existing pod before starting its replacement.

### Core chart values

| Value key | Default | Purpose |
|---|---|---|
| `image.repository`, `image.tag`, `image.pullPolicy` | `sparkles`, `""` (`appVersion`), `IfNotPresent` | Container image reference (build and push your own image). |
| `server.port`, `server.logFormat`, `server.logLevel` | `3030`, `json`, `""` | Listener port, log format, and `RUST_LOG`. |
| `server.shutdownGrace`, `terminationGracePeriodSeconds` | `20`, `40` | Graceful drain window; chart validation requires `terminationGracePeriodSeconds > server.shutdownGrace`. |
| `server.allowOpenNetwork`, `server.publicHosts`, `server.clusterDomain` | `false`, `[]`, `cluster.local` | Either `allowOpenNetwork: true` or `auth.enabled: true` is required. Service, Ingress, and HTTPRoute hosts are added to `--public-host` automatically. |
| `server.watchConfig`, `restartOnConfigChange` | `true`, `false` | Live reload of mounted ConfigMaps/Secrets via `--watch-config`, or pod rollout via checksum annotations. |
| `auth.enabled`, `auth.config`, `auth.existingSecret`, `auth.existingConfigMap` | `false`, `""`, `""`, `""` | Configures `--auth-config` (inline `auth.config` renders into a Secret). |
| `backup.enabled`, `backup.config`, `backup.existingSecret`, `backup.existingConfigMap` | `false`, `""`, `""`, `""` | Configures `--backup-config`. |
| `settings`, `rateLimits` | `{}`, `{}` | Rendered into the ConfigMap as `--settings` and `--rate-limit-config` JSON. |
| `models.config`, `models.secrets`, `models.delivery`, `models.manifest` | `{}`, `{}`, `none`, `{models: []}` | Model providers, Secret-backed API keys (`--model-secret`), and local model delivery (`none`, `download`, `pull`, `image`, `imageCopy`). |
| `ocr.enabled`, `ocr.models.*` | `false`, `/ocr-models` | Switches to the `-ocr` image and mounts PP-OCR models from a PVC or OCI image volume. |
| `persistence.enabled`, `persistence.size`, `persistence.accessModes`, `persistence.retentionPolicy` | `true`, `20Gi`, `[ReadWriteOnce]`, `Retain` | PVC configuration for `/data` (disabling uses an ephemeral `emptyDir`). |
| `service`, `ingress`, `httpRoute`, `podDisruptionBudget` | `ClusterIP:3030`, disabled, disabled, disabled | Service exposure and eviction policy (avoid `maxUnavailable: 0` on single-replica drains unless intended). |
| `resources`, `tmp` | `500m`/`1Gi` req, `4Gi` limit | Container CPU/memory budgets and `/tmp` emptyDir sizing for upload spooling. |

The chart enforces a hardened security context (`runAsNonRoot: true`, uid/gid `10001`,
`readOnlyRootFilesystem: true`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`,
`automountServiceAccountToken: false`).

### Health probes

| Probe | Endpoint | Default timing | Role |
|---|---|---|---|
| `probes.startup` | `GET /$/ping` | `periodSeconds: 5`, `failureThreshold: 360`, `timeoutSeconds: 4` | Waits for the HTTP listener to bind without restarting slow dataset opens. |
| `probes.readiness` | `GET /$/ready` | `periodSeconds: 10`, `failureThreshold: 3`, `timeoutSeconds: 4` | Gates Service traffic until all datasets open cleanly (add `--ready-ignore-failed` in `server.extraArgs` to tolerate a failed dataset). |
| `probes.liveness` | `GET /$/ping` | `periodSeconds: 30`, `failureThreshold: 4`, `timeoutSeconds: 5` | Restarts the container only if the server process stops responding. |

Set `probes.scheme: HTTPS` when passing `--tls-cert` via `server.extraArgs`. See
[Kubernetes (Helm)](../USAGE.md#kubernetes-helm).

## NixOS (`services.sparkles`)

The flake output `nixosModules.default` defines `services.sparkles`, running Sparkles as
a hardened systemd service storing state in `/var/lib/sparkles`.

| Option | Default or example | Behaviour |
|---|---|---|
| `enable`, `installCli` | `false`, `true` | Enables the systemd service and adds `sparkles` to the system PATH. |
| `listenAddress`, `port`, `openFirewall`, `unixSocket` | `127.0.0.1`, `3030`, `false`, `null` | Network binding; non-loopback `listenAddress` asserts `auth.configFile` or `allowOpenNetwork = true`. |
| `datasets.<name>` | `{}` | Declares persistent (`/var/lib/sparkles/declarative/<name>`), `type = "mem"`, or existing `path` datasets (protected from API deletion with `409 declared-dataset`). |
| `auth.configFile`, `tls.certFile`, `tls.keyFile` | `null` | External secret paths outside the Nix store; reloaded via `systemctl reload sparkles` (SIGHUP). |
| `nginx.enable`, `nginx.virtualHost`, `nginx.clientMaxBodySize` | `false`, none (required when enabled), `"4g"` | Configures an nginx virtual host with streaming proxy settings, `--public-host`, and trusted `X-Forwarded-For`. |
| `queryTimeout`, `resultCacheMb`, `readOnly`, `allowService`, `unionDefaultGraph` | `60`, `512` MiB, `false`, `true`, `false` | Typed server tuning flags (`resultCacheMb` defaults to `512` MiB); `extraArgs` passes any additional `serve` options. |
| `loadDir`, `maxTasks`, `maxClones`, `shutdownGrace` | `null`, defaults, `20` | Read-only `LOAD <file:...>` root, task caps, and graceful stop (`TimeoutStopSec = shutdownGrace + 15`). |
| `backup.configFile`, `backup.fsRoots`, `backup.maxTasks` | `null`, `[]`, default | Configures `--backup-config` and creates writable directories for filesystem repositories. |
| `secretsKeyFile` | `null` | Passes a root-owned sealing key via systemd `LoadCredential` (`--secrets-key credential:secrets-key`). |
| `models.settings`, `models.configFile`, `models.secrets.<name>`, `models.dir`, `models.download` | `null`, `"off"` | Declares `/etc/sparkles/models.json`, file/env secret references, and read-only Nix-built local model stores (`legacyPackages.<system>.modelSnapshots`). |
| `settings.defaults`, `settings.datasets.<name>`, `settings.server.locked` | `{}` | Generates `/etc/sparkles/settings.json` (`--settings`), validated at build time with `sparkles settings check` and reloaded on SIGHUP. |
| `compaction.auto.enable`, `compaction.auto.maxRunning` | `true`, `null` | Toggles server-wide automatic compaction (`--no-auto-compact`) and concurrency (`--auto-compact-max-running`). Per-dataset thresholds live in `/$/compaction/{ds}`. |
| `mcp.enable`, `mcp.allowUpdate`, `mcp.datasets` | `false`, `false`, `[]` | Enables `/$/mcp` and restricts exposed datasets. |
| `metrics.fusekiNames`, `metrics.listenAddress` | `false`, `null` | Exposes Fuseki metric names and optional dedicated metrics scrape listener. |

See [Deploying on NixOS](../USAGE.md#deploying-on-nixos) for SOPS/agenix credential
patterns and `LoadCredential` examples.

## Home Manager (`programs.sparkles`)

The flake output `homeModules.default` provides `programs.sparkles` for per-user CLI
installation and declarative client configuration without adding a `home-manager` flake
input.

| Option | Target file | Behaviour |
|---|---|---|
| `enable` | user profile | Installs the `sparkles` binary, bash/zsh/fish shell completions, and man pages. |
| `server` | feeds `memory.toml` and Codex MCP | Default remote server URL for `memory` and Codex MCP entries (other commands use `--server`, `SPARKLES_SERVER`, or `sparkles auth login`). |
| `memory.server`, `memory.dataset`, `memory.settings` | `$XDG_CONFIG_HOME/sparkles/memory.toml` | Written when `memory.dataset` or `memory.settings` is set; supports `skip-projects`, `transcripts`, `redact`, `claude-dir`, and `codex-dir`. |
| `memory.hooks.harnesses`, `memory.hooks.briefOnly`, `memory.hooks.transcripts` | agent config (`claude-code`, `codex`) | Declares memory hooks, extraction skill, and Codex MCP entry when Home Manager's agent modules are enabled. |
| `backup.settings` | `$XDG_CONFIG_HOME/sparkles/backup.toml` | Read-only Nix-store backup repository configuration for `sparkles backup` and `sparkles repo` (reference secret files/env vars, never inline credentials). |
| `fmt.settings` | `~/.sparklesfmt.toml` | User-wide formatter and `[lint]` defaults (overridden by any nearer project `.sparklesfmt.toml`). |

The Home Manager module never manages `credentials.toml`; run `sparkles auth login` once
per host or export `SPARKLES_TOKEN` for headless sessions. See
[Home Manager](../USAGE.md#home-manager).

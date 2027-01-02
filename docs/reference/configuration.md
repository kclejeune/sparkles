---
description: Lookup reference for sparkles serve flags, configuration files, environment variables, and Docker, Kubernetes Helm, NixOS, and Home Manager options.
---

# Config, flags, and environment

Explicit CLI flags override environment values, which override the [configuration
documents](../USAGE.md#deployment-limits). A pinned value rejects a conflicting
override. Locks in the settings section restrict runtime changes. Operational walkthroughs and
sizing advice live in [Configuration and sizing](../deploy/configure.md) and
[Deployment options](../deploy/choose-a-deployment.md).

## `sparkles serve` flags

The server binds `127.0.0.1:3030` by default and refuses non-loopback addresses without
`--auth-config` unless `--allow-open-network` (`SPARKLES_ALLOW_OPEN_NETWORK=1`) is set.
Reloadability indicates whether a change applies live via SIGHUP or `--watch-config` (2 s
polling on Unix) or requires a process restart.

### Network, TLS, authentication, and proxies

| Flag | Default | Reload | Behaviour |
|---|---|---|---|
| `--data-dir DIR` | `./data` | `restart` | Directory holding dataset registry, persistent stores, and sealed state. |
| `--config PATH`, `--dry-run` | unset, off | mixed | Repeatable JSONC or YAML inputs accept disjoint sections. The `--deployment` alias remains available. A dry run prints the plan without binding. |
| `--host ADDR`, `--port N` | `127.0.0.1`, `3030` | `restart` | TCP listener (`SPARKLES_HOST`, `SPARKLES_PORT`; `--port 0` picks an ephemeral port). |
| `--unix-socket PATH` | unset | `restart` | Unix domain socket listener for local reverse proxies. |
| `--auth-config FILE` | unset (open) | `live` | TOML authentication and RBAC policy; reloads on SIGHUP or `--watch-config`. |
| `--allow-open-network` | off | `restart` | Permits non-loopback bind without `--auth-config` (logs a startup warning). |
| `--public-host NAME` | none | `restart` | Repeatable `Host` allowlist for open servers (`421` on mismatch). |
| `--tls-cert FILE`, `--tls-key FILE` | unset | `live` | PEM HTTPS certificate and private key; hot-reloaded on change. |
| `--tls-profile PROFILE` | `hybrid` | `restart` | TLS 1.3 with post-quantum hybrids (`hybrid`, `hybrid-only`, `post-quantum`, `cnsa2`, `classical`, `legacy`). |
| `--tls-client-ca FILE`, `--tls-client-auth MODE` | unset, `optional` | `restart` | Mutual TLS client certificate verification (`optional` or `required`). |
| `--tls-client-crl PATH`, `--tls-client-crl-mode MODE` | none, `require` | `live` | Repeatable CRL file or directory (`require` fails closed on missing or expired CRL; `best-effort` allows). |
| `--tls-client-min-rsa-bits N` | `3072` | `restart` | Minimum RSA key size in client certificate chains (floor `2048`). |
| `--hsts-max-age SECS` | off | `restart` | Emits `Strict-Transport-Security` on HTTPS responses. |
| `--max-connections N`, `--max-connections-per-peer N` | `4096`, `256` | `restart` | Global and per-peer connection caps (loopback and trusted proxies exempt from per-peer cap). |
| `--http-header-timeout S`, `--http-idle-timeout S` | `75`, `75` | `restart` | Deadlines for unfinished headers and idle keep-alive connections. |
| `--http-max-headers N`, `--http-max-header-kb N` | `100`, `408` | `restart` | Per-request header count and size limits (`431` on HTTP/1). |
| `--http2-max-streams N`, `--http2-ping-interval S` | `200`, `30` | `restart` | Concurrent HTTP/2 streams per connection and dead-peer keep-alive ping interval. |
| `--cors-origin ORIGIN` | none | `restart` | Repeatable allowed browser origin; open servers reject cross-origin writes (`403`). |
| `--rate-limit SPEC`, `--rate-limit-config FILE` | off (`preauth=30/min,burst=60` with auth) | `live` (file) | Per-client rate and concurrency limits (`query=100/s,burst=200,concurrency=64`). |
| `--rate-limit-trusted-proxy CIDR`, `--rate-limit-trusted-proxy-header H` | none, `x-forwarded-for` | `restart` | Trusts forwarded client IP and `X-Forwarded-Proto` only from listed CIDRs or `unix`. |
| `--watch-config[=BOOL]` | on (Unix with reloadable files) | `restart` | Polls reloadable config files every 2 s (`SPARKLES_WATCH_CONFIG=0` disables). |
| `--shutdown-grace S` | `20` | `restart` | Drain period on SIGTERM or SIGINT before cancelling active requests. |

### Deadlines, memory, spill, and request limits

Several defaults are `0` (unlimited) for local workflows; set explicit caps before serving
untrusted callers.

| Flag | Default | Reload | Behaviour |
|---|---|---|---|
| `--timeout S`, `--update-timeout S`, `--max-timeout S` | `60`, `0`, `1800` | `restart` | Default query, update (`0` unlimited), and maximum caller-requested timeouts in seconds. |
| `--stream-idle-timeout S`, `--stream-transfer-timeout S` | `60`, unset | `restart` | Idle and total deadlines for streamed request and response bodies. |
| `--query-memory-mb N`, `--total-query-memory-mb N` | host-scaled (max `8192`, `small`: `1024`), 50% remaining RAM (`small`: `2048`) | `restart` | Per-query budget and shared admission pool (`--query-admission-wait 2` s). |
| `--spill on\|encrypted\|off`, `--spill-dir DIR` | `on`, `<data>/.spill` | `restart` | Disk spill mode and directory (`--spill-max-mb` 25% free up to `65536`; `--query-spill-mb 16384`). |
| `--max-result-mb N`, `--max-export-mb N` | `1024`, `0` | `restart` | Maximum serialized query response and Graph Store or projection export size in MiB. |
| `--max-rows N`, `--max-rows-produced N` | `200000000`, `0` | `restart` | Intermediate row cap and optional total produced operator row cap. |
| `--max-query-body-mb`, `--max-update-body-mb`, `--max-admin-body-mb`, `--max-upload-mb` | `16`, `256`, `16`, `4096` | `restart` | HTTP body limits in MiB (`/api/v1/auth/*` 64 KiB; `--max-decompressed-mb 65536`). |
| `--min-free-disk-mb N`, `--max-mem-dataset-mb N`, `--max-dataset-mb N` | `1024`, 25% RAM (`64..=4096`), `0` | `restart` | Free-disk reserve, in-memory dataset cap, and default persistent dataset quota (`507`). |
| `--max-tasks N`, `--max-clones N`, `--backup-max-tasks N` | CPU-scaled (`2..=8`), `1..=4`, `1..=4` | `restart` | Background maintenance, dataset clone, and backup concurrency caps. |
| `--offline`, `--disable-ai` | off, off | `restart` | Refuse every outbound request, or only the AI features that call a provider. Both lock the matching [runtime switch](../API.md#kill-switches). |
| `--outbound-timeout S`, `--outbound-max-mb N`, `--no-service`, `--outbound-allow HOST` | `60`, `32`, off, none | `restart` | Outbound `SERVICE` and `LOAD` policy (`--outbound-allow-private` permits private IPs; aggregate `128` MiB). |

HTTP ingress and response queues track queued requests, decoder output, body buffers, and
encoded responses separately in `/api/v1/server/memory`, each bounded to one-sixteenth of
available memory (`4 MiB` to `256 MiB`). Single buffers past the cap return `413`;
pre-response contention returns `503`. The Bolt listener reserves a separate input pool
with the same bounds.

### Datasets, optional services, and observability

| Flag | Default | Reload | Behaviour |
|---|---|---|---|
| `--mem NAME`, `--mount NAME=PATH`, `--fuseki-config PATH` | none | `restart` | Mount in-memory datasets, existing local databases, or a Fuseki `config.ttl` directory. |
| `--dashboard-dir DIR` | none | `restart` | Repeatable directory of read-only [dashboard definitions](#dashboard-directories) (`SPARKLES_DASHBOARD_DIRS`). |
| `--settings FILE`, `--model-config FILE` | unset | `live` | Layered JSON dataset settings and model provider configuration; reloaded on SIGHUP or poll. |
| `--secrets-key SOURCE` | `credential:sparkles-secrets-key`, else `<data>/secrets.key` | `restart` | 32-byte key sealing `/api/v1/server/secrets` (`file:`, `ring-file:`, `env:`, `credential:`, `command:`, or `none`). |
| `--lock-config` | off | `restart` | Rejects runtime configuration edits with HTTP 409 and `locked-by-config`. Data operations remain available. |
| `--read-only`, `--allow-dry-runs` | off, off | `restart` | Rejects all commits; `--allow-dry-runs` permits dry-run previews on a read-only server. |
| `--backup-config FILE`, `--segment-tier-config FILE` | unset | `live` (backup) | Backup repository and policy TOML; S3 segment tier configuration TOML (`restart`). |
| `--replica-of URL`, `--replicate DS`, `--replication-config FILE` | unset | `live` (file) | Async `main`-branch replication follower configuration and peer settings. |
| `--mcp`, `--bolt-bind ADDR` | off, unset | `restart` | Enables Streamable HTTP MCP (`/mcp`) and optional read-only Bolt listener. |
| `--metrics-addr ADDR`, `--metrics-fuseki-names`, `--otel`, `--otel-logs` | unset, off, off, off | `restart` | Dedicated Prometheus listener, Fuseki metric names, and OpenTelemetry OTLP export. |
| `--load-dir DIR`, `--git-sync-root DIR`, `--prewarm` | unset, unset, off | `restart` | `LOAD <file:...>` root, Git sync repository root, and background startup page prewarming (up to 4 GiB). |

## Unified configuration and file schemas

`--config PATH` (repeatable) and `SPARKLES_CONFIG` load version 1 JSONC (`.json`,
`.jsonc`) or single-document YAML 1.2 (`.yaml`, `.yml`) files. Duplicate keys, YAML
anchors, aliases, and custom tags fail validation. Files compose through top-level
`include` arrays (resolved relative to the including file, cycle-checked). Files can add
distinct names to `instances`, `settings.datasets`, `settings.defaults.prefixes`,
`models.providers`, `sources.registries` and `connections.connections`. Declaring the same
name or any other setting in two files fails with an error that identifies the key and
both files. [Composing configuration files](../deploy/configure.md#composing-configuration-files)
gives an example.

Each document carries `version: 1`, optional `$schema`, `include`, `pinned` (server fields
rejecting conflicting overrides), and up to eleven domain sections: `server`, `datasets`,
`settings`, `models`, `rateLimits`, `connections`, `sources`, `auth`, `backup`,
`replication`, and `dashboards`. Run `sparkles config schema` for the build's JSON Schema,
`sparkles config check --config FILE` to validate offline, and
`sparkles config show --effective --config FILE` to inspect resolved values and field
provenance (`default`, `config:PATH`, `env:VAR`, `cli:--flag`). Each entry of a merged map
reports the file that declares it. A backslash escapes each dot, opening bracket or
backslash inside a name in a provenance path.

Precedence runs from explicit CLI flags to environment variables, configuration
documents, and built-in defaults. Declared sections govern runtime mutability:

- **Declared sources, backups, and replication:** declared `sources` catalogs shadow runtime files and reject runtime edits with `409 locked-by-config`. Declared `backup` and `replication` entries stay protected against runtime mutation unless `--lock-config` locks the whole server.
- **Field-level locks:** layered `settings` and `models` sections enforce locks listed in `server.locked` or per-dataset `locked` arrays.
- **Server-wide lock:** `--lock-config` (or `server.lockConfig: true`) rejects runtime configuration edits and token minting with `409 locked-by-config`. Data reads, writes, session or revoke calls, secret rotation, and replication transitions remain active.

Live reloads and sealed secrets follow separate rules:

- **Live reload:** on Unix, `--watch-config` (on by default) polls reloadable files every 2 s through symlinks and `SIGHUP` reloads immediately, keeping the active generation on invalid edits. Listener, bind, TLS profile, and storage-path changes require a restart.
- **Sealing keys:** `--secrets-key` accepts `file:PATH`, `ring-file:PATH` (absolute path to a JSON format 1 key ring, primary key first; external files accept mode `0440` with the service GID), `env:VAR`, `credential:NAME`, `command:CMD`, or `none`. Create an offline recovery kit before retiring a generated key with `sparkles server secrets rekey --recovery-kit --data-dir DIR --output FILE`.

Backup restores handle configuration files defensively:

- **Dataset backups:** capture the fourteen additional runtime configuration files from the placement registry (requiring `dataset-config/1`), reject symlinks, strip embedding providers from active `vector.json`, and quarantine `git-sync.json`, `graphrag.json`, `memory.json`, `ontology-classify.json`, and the original `vector.json` under `restore-paused/`.
- **Whole-server backups:** record a checked advisory `config-provenance/1` blob (`sparkles backup show RUN --repo REPO --format json`) and quarantine server policies, registrations, notifications, watches, connections, and `models.json` under `restore-paused/`.

### Dashboard directories

`dashboards.provisioning.dirs` lists directories of dashboard definitions that the server
offers read-only beside the saved dashboards. Each directory holds JSON, JSONC or YAML
files. A relative path in the list resolves against the directory of the file that declares
it, including an included file.

```yaml
version: 1
dashboards:
  provisioning:
    dirs: [/etc/sparkles/dashboards, ./dashboards]
```

The `dashboards` section belongs to one file, which can be an included one. The repeatable
`--dashboard-dir DIR` flag names directories on the command line. The flags replace a
non-empty `SPARKLES_DASHBOARD_DIRS`, which replaces the declared list, and either one works
without a declared list. Relative paths in the flags and the variable resolve against the
working directory of the server. Listing `dashboards` in `pinned` refuses a start whose
flags or environment select other directories.

Startup and `sparkles config check` require each selected directory to exist, whichever
source names it, unless `config check` runs with `--no-preflight`. The server reads the
definitions again on each request, so an edited file takes effect without a reload. An
invalid file leaves the previous definitions in place. Changing the list of directories
requires a restart.

### Named instances

A version 1 root can also declare `instances`, `storage.layout`, `defaultInstance`
and `startupInstance`. These fields describe client targets. The server validates
them without opening extra catalogs or listeners. The separate `connections`
section continues to describe data sources such as SQLite.

```yaml
version: 1
storage: {layout: native}
defaultInstance: test
startupInstance: desk
instances:
  desk:
    kind: embedded
    environment: local
    dataDir: ./catalog
    dataset: main
  test:
    kind: remote
    environment: staging
    url: https://test.example.org/graphs
    dataset: books
```

Names match `[a-z][a-z0-9_-]{0,62}` except for `self` and `desktop`. Each
definition belongs to one file. Both selections must name declared instances
after composition. The optional dataset is unqualified. A badge of `local`,
`staging` or `prod` grants no permissions. Embedded entries require `local`
and accept a catalog directory relative to their file or an absolute path.
Remote entries require an HTTP or HTTPS deployment base without credentials,
a query or a fragment. Outside loopback the CLI requires HTTPS unless the
command explicitly allows HTTP for that invocation.

Desktop starts with `startupInstance`, then `defaultInstance`, then the unnamed
workspace. [The launcher](../USAGE.md#workbench-launch) checks explicit
targets and `SPARKLES_SERVER` first. The browser on a remote deployment uses
that deployment's own login and instance list.

The optional [`web` object](../deploy/configure.md#published-workbenches)
sets `name`, `environment` and an ordered `publish` list of remote keys.
The list changes on reload. The server rejects a repeated hostname even
when the URLs have different ports or deployment prefixes.

[CLI commands](../USAGE.md#named-instances) read explicit roots first, then
`SPARKLES_CONFIG`. Serve and inspection retain the `SPARKLES_DEPLOYMENT`
fallback. Serve stops there. Client discovery looks for `sparkles.json`,
`sparkles.jsonc`, `sparkles.yaml` or `sparkles.yml` in the native application
config directory for `io.github.kclejeune.sparkles` and in the XDG config
directory for `sparkles`. [Desktop](../../desktop/README.md#storage-layout)
uses the same search, including on macOS. Links to one file count once.
Distinct files require an explicit choice. Discovery creates no files.

The native layout follows the application config and data directories. The XDG
layout uses `$XDG_CONFIG_HOME/sparkles` and `$XDG_DATA_HOME/sparkles`, with
`~/.config` and `~/.local/share` as the respective base directories when unset
or empty. Overrides must be absolute. An implicitly discovered XDG root defaults
to XDG. Other roots default to native. Each instance can override the root
layout. A managed catalog lives under `workspaces/NAME` in its data directory.
An explicit `dataDir` wins. Layout changes leave login records and server paths
in place. Upgrade strict readers before adding these fields.

[Local recovery](../../desktop/README.md#local-recovery) uses a private
version 1 `.desktop-owner.json` in each new managed workspace. The record
binds its name and layout to its directory identity. A version 1
`.desktop-recovery.json` blocks catalog and store opens until Desktop finishes
the wipe or restores the original files. Desktop uses a separate version 1
`.desktop-reset.json` in the layout's config directory for preference edits.
These files are outside the unified document and its includes.

[Desktop sharing](../USAGE.md#running-local-owners) writes a private version 1
`desktop-session.json` in the global config directory of the active layout.
On Unix the directory requires mode `0700` and the file requires `0600`.
Windows requires a user-only ACL. The runtime overlay records the loopback
origin, generation, expiry and channel for each shared name. It contains no
credentials. Static roots and includes reject `sessions`. The overlay rejects
includes and deployment fields. A stale entry grants no access.

| File or setting | Format | Reload | Scope and sections |
|---|---|---|---|
| `sparkles.json` / `sparkles.yaml` (`--config`) | JSONC / YAML 1.2 | mixed | Version 1 roots compose separate deployment sections and named client instances. Each instance has one defining file. |
| `settings.json` (`--settings`) | JSON | `live` | `defaults`, per-dataset `datasets.<name>`, and `server.locked` arrays locking assistant, memory, ingest, or model fields against runtime HTTP writes (`409 locked-by-config`). |
| `auth.toml` (`--auth-config`) | TOML | `live` | `[[users]]`, `[[users.grants]]`, `[roles]`, `[[tokens]]`, `[oidc]`, `[cloudflare_access]`, `[proxy]`, and `[[protections]]` (union semantics across dataset, graph, and triple rules). |
| `models.json` (`--model-config`) | JSON | `live` | Named LLM and embedding providers (`ollama`, `openai`, `anthropic`, local Candle snapshots), model IDs, endpoints, and secret references. |
| `assistant.json` (per-dataset setting) | JSON | `live` (API) | Per-dataset Ask role overrides, data-sharing policy (`send`), repair limits, token budgets, deadlines, and history retention days. |
| `memory.json` / `memory.toml` | JSON / TOML | `live` | Agent memory graphs, `agents.<name>.sparqlUpdates` (`immediate` default or `review`), consolidation, retention, CLI filters, and default dataset. |
| `geo.json` (`--geo NAME=FILE`) | JSON | `restart` | Spatial index predicates, default CRS, haversine versus geodesic distance mode, and GeoSPARQL topological rewrite toggle. |
| `.sparklesfmt.toml` | TOML | per-run | Formatter line width, indentation, prefix sorting, canonicalization, and `[lint]` rule severities for `sparkles tools fmt`, `sparkles tools lint`, and `sparkles tools lsp`. |

## Environment variables

Command-line flags override environment variables unless stated otherwise. User-defined
secret references (`--secrets-key env:VAR`, `--embedding-secret NAME=env:VAR`, S3
credentials, model API keys, and webhook secrets) also read the named variable.

### Server, CLI, and HTTP runtime

| Variable | Default | Valid values | Purpose |
|---|---|---|---|
| `SPARKLES_SERVER` | Saved default in `logins.json` | HTTP or HTTPS URL | Default remote server URL for CLI commands and `Client::from_env`. |
| `SPARKLES_TOKEN` | [Saved login](../USAGE.md#saved-logins) | Non-empty bearer token | Overrides stored bearer token for CLI requests, clients, and `sparkles tools lsp`. |
| `SPARKLES_HOST`, `SPARKLES_PORT` | `127.0.0.1`, `3030` | Bind address, TCP port | Default listener address and port for `sparkles serve`. |
| `SPARKLES_CONFIG` | Unset | Filesystem path | Default root document for serve, config check and config show. The legacy `SPARKLES_DEPLOYMENT` applies when neither a flag nor this variable supplies a path. |
| `SPARKLES_IRI_MODE` | `strict` | `strict` or `lenient` | IRI validation mode for OWL functional-style and OWL/XML files (`--iri-mode` overrides). |
| `SPARKLES_TLS_PROFILE` | `hybrid` | `hybrid`, `hybrid-only`, `post-quantum`, `cnsa2`, `classical`, `legacy` | TLS profile for listeners, client connections, and replication. |
| `SPARKLES_TLS_IDENTITY` | Unset | Path to PEM cert and key | Client certificate presented for mutual TLS connections. |
| `SPARKLES_TLS_PKCS11_MODULE`, `SPARKLES_TLS_PKCS11_URI`, `SPARKLES_TLS_PKCS11_PIN` | Unset | Absolute path, `pkcs11:` URI, PIN | Hardware or software PKCS#11 client certificate key configuration. |
| `SPARKLES_ALLOW_OPEN_NETWORK` | `false` | Boolean (`1`/`0`, `true`/`false`, `yes`/`no`, `on`/`off`) | Allows `serve` to bind off loopback without `--auth-config`. |
| `SPARKLES_WATCH_CONFIG` | Auto on Unix | Boolean | Controls 2-second config file polling and live reload on `serve`. |
| `SPARKLES_SECRETS_KEY` | `credential:sparkles-secrets-key`, else `<data>/secrets.key` | `file:`, `ring-file:`, `env:`, `credential:`, `command:`, or `none` | 32-byte key source sealing `/api/v1/server/secrets` (requires `backup` feature except `none`). |
| `SPARKLES_BACKUP_CONFIG` | `$XDG_CONFIG_HOME/sparkles/backup.toml` (CLI), unset (`serve`) | Filesystem path | Backup repository and policy TOML path. |
| `SPARKLES_SEGMENT_TIER_CONFIG` | Unset | Filesystem path | S3 segment tier bucket and local cache TOML path for `serve`. |
| `SPARKLES_STREAM_IDLE_TIMEOUT` | `60` | Positive seconds | Maximum idle wait for unread streamed HTTP response bytes or EOF. |
| `SPARKLES_STREAM_TRANSFER_TIMEOUT` | Unset | Positive seconds | Optional absolute transfer deadline for streamed HTTP responses. |
| `SPARKLES_DASHBOARD_DIRS` | Unset | Directory paths, separated as in `PATH` | Read-only dashboard directories. A non-empty value replaces [`dashboards.provisioning.dirs`](#dashboard-directories), and `--dashboard-dir` replaces both. |
| `SPARKLES_UI_DIR` | Embedded bundle | Directory path | Serves web UI static assets from disk instead of the compiled bundle. |
| `SPARKLES_HEALTHCHECK_PORT`, `SPARKLES_HEALTHCHECK_URL` | `3030`, `127.0.0.1:$SPARKLES_HEALTHCHECK_PORT` | Port or URL | Target address probed by `scripts/docker-healthcheck.sh` against `/api/v1/server/ready`. |

### Storage, query execution, models, and memory

| Variable | Default | Valid values | Purpose |
|---|---|---|---|
| `SPARKLES_INDEX_FORMAT` | `partitioned` | `flat` (`5`), `partitioned` (`6`), `lsm` (`7`, Unix only) | Index format for the first build of a new persistent dataset; existing datasets keep their format. |
| `SPARKLES_DISABLE_OPTIMIZATIONS` | Unset | `all` or comma-separated `Optimizations::NAMES` | Disables named SPARQL planner or executor fast paths process-wide. |
| `SPARKLES_GEO_CRS` | Built-in CRSs | Path to JSON CRS file | Custom projected GeoSPARQL CRS definitions mapping IRIs to proj4 strings. |
| `SPARKLES_TEXT_DICTS` | `<data>/text-dicts` | Directory path | Directory holding installed `.sdict` dictionaries for `ja-dict`, `zh-dict`, and `ko-dict`. |
| `RAYON_NUM_THREADS` | Host parallelism (P-core reserve on hybrid Linux) | Positive integer | Sizes the global Rayon query thread pool. |
| `SPARKLES_MODELS_DIR` | `<data>/models` | Directory path | Local model store directory for pinned snapshots and manifests. |
| `SPARKLES_MODELS_DOWNLOAD` | `off` | `off` or `on` | Permits `serve` to download missing pinned snapshots named by local embedding providers. |
| `SPARKLES_HUB_ENDPOINT`, `HF_TOKEN` | `https://huggingface.co`, unset | URL, token string | Hugging Face Hub mirror URL and authentication token for gated model pulls. |
| `CANDLE_NUM_THREADS`, `CANDLE_CPU_MASK` | `1`, Linux affinity list | Positive integer, CPU index list | Controls local Candle embedding thread count and CPU affinity. |
| `SPARKLES_MEMORY_DATASET` | `dataset` in `memory.toml` | Dataset name | Default dataset for `sparkles ai memory` commands. |
| `SPARKLES_MEMORY_WATCH_EVENTS` | Unset (unlimited) | Non-negative integer | Stops `sparkles ai memory sync --watch` after N completed sync cycles (initial sync counts). |

### Logging, OpenTelemetry, bindings, and system variables

| Variable | Default | Valid values | Purpose |
|---|---|---|---|
| `RUST_LOG` | `sparkles=info,sparkles_server=info,tower_http=warn` on `serve` | `tracing_subscriber` directives | Log filter written to standard error (`warn` on most CLI commands). |
| `OTEL_SDK_DISABLED` | `false` | `true` disables | Disables OpenTelemetry export regardless of other OTLP flags. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Unset | Collector URL | Shared OTLP endpoint (per-signal overrides: `*_TRACES_*`, `*_METRICS_*`, `*_LOGS_*`). |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` | `http/protobuf` or `grpc` | Default OTLP transport protocol (per-signal overrides supported). |
| `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` | `otlp`, `otlp`, `--otel-logs` | `otlp` or `none` | Per-signal OpenTelemetry exporter activation. |
| `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` | `sparkles`, unset | String, `k=v,...` | OpenTelemetry service name and resource attributes. |
| `SPARKLES_NODE_NATIVE` | Bundled addon | Path to `.node` binary | Overrides the native N-API addon loaded by `@sparkles-db/engine`. |
| `SPARKLES_API`, `VITE_FMT_WASM`, `VITE_PATTERN_WASM` | `http://localhost:3030`, enabled, enabled | URL, `off` | Vite dev proxy target and browser WASM module switches for the web UI. |
| `SPARKLES_CLAUDE_MANAGED_DIR`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME`, `COPILOT_HOME`, `AIDER_CHAT_HISTORY_FILE` | OS defaults | Directory or file path | Coding-assistant roots scanned by `sparkles ai memory import`. |
| `CREDENTIALS_DIRECTORY`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME` | Systemd or XDG defaults | Directory paths | Credential files (`credential:NAME`), login records, `backup.toml`, caches, and sync state. |
| `HOME`, `USER`, `LOGNAME`, `HOSTNAME`, `COMPUTERNAME`, `VISUAL`, `EDITOR`, `BROWSER`, `DISPLAY`, `WAYLAND_DISPLAY`, `SSH_CONNECTION`, `SSH_TTY` | OS defaults | Strings | Local actor attribution, interactive editor, and browser versus device login detection. |
| `AWS_REGION`, `AWS_DEFAULT_REGION` | Unset | AWS region | Fallback S3 region for backup repositories and segment tiering. |

### Diagnostics, fault injection, and conformance harnesses

| Variable | Default | Valid values | Purpose |
|---|---|---|---|
| `SPARKLES_NO_IN_PLACE` | Enabled on multi-threaded runtimes | Any value disables | Forces all blocking HTTP handlers onto the blocking thread pool. |
| `SPARKLES_IO_HINTS` | `on` | `off`, `0`, `false` disables | Controls kernel `madvise` random-access and read-ahead hints on mmap files. |
| `SPARKLES_GROUP_COMMIT` | `on` | Boolean | Enables or disables shared WAL fsync across concurrent commits. |
| `DLTRACE`, `SPARKLES_ROOTED_MARKER_DIAG`, `SPARKLES_TIERD_DATA_DIAG` | Off | Any value, `1` or `2`, `1` | Diagnostic traces for OWL DL classification, rooted nominals, and Tier-D datatypes. |
| `SPARKLES_FMT_FAULT`, `SPARKLES_TEST_ALGO_STATS_DIR`, `SPARKLES_TEST_JVM_ALGORITHM_DIR` | Off | `drop-token`, directory path | Feature-gated fault injection and binding probe test hooks. |
| `SPARKLES_W3C_DIR`, `SPARKLES_W3C_FILTER`, `SPARKLES_W3C_VERBOSE`, `SPARKLES_W3C_SPILL`, `SPARKLES_W3C_AGGREGATE_ERRORS` | Unset | Path, substring, flag, `plain\|encrypted`, mode | W3C SPARQL conformance suite location, filtering, and spill or aggregate-error test modes. |
| `SPARKLES_RDF_TESTS_DIR`, `SPARKLES_OWL2_TESTS`, `SPARKLES_JSONLD_SUITES`, `SPARKLES_JSONLD_FILTER`, `SPARKLES_JSONLD_VERBOSE` | Unset or `.artifacts/test-suites/w3c` | Path, substring, flag | W3C RDF syntax, OWL 2, and JSON-LD 1.1 conformance test suite controls. |
| `SPARKLES_SHACL_TESTS`, `SPARKLES_SHEX_TESTS`, `SPARKLES_TCK_DIR`, `SPARKLES_TCK_REQUIRED`, `SPARKLES_TCK_SUGGEST`, `SPARKLES_TEST_SOFTHSM` | Unset or sibling checkout | Paths and flags | W3C SHACL, ShEx, openCypher TCK, and SoftHSM PKCS#11 test suite controls. |

## Packaging options

### Packaging parity

Docker Compose (`compose.yaml`, `deploy/compose.locked.yaml`), Kubernetes Helm
(`deploy/helm/sparkles`), Kustomize (`deploy/kustomize`), NixOS (`services.sparkles`),
and Home Manager (`programs.sparkles`) share one configuration contract: version 1 public
JSONC or YAML documents (`sparkles.json` or `sparkles.yaml`), separate mounted credential
files (`auth.toml` and `ring.json` at mode `0440` where used), `--lock-config` support,
`/api/v1/server/live` and `/api/v1/server/ready` probes, and a `catalog` child directory
under `/var/lib/sparkles` on container volumes for atomic whole-server restore. See
[Deployment plans](../../deploy/README.md) for parity verification.

### Docker and Compose

The root `Dockerfile` packages Debian 13 (`trixie-slim`) running as unprivileged uid/gid
`10001` (`sparkles`). Build arguments are `FEATURES`, `NO_DEFAULT_FEATURES=1`,
`KEEP_DEBUGINFO=1`, `BUILD_JOBS`, and `DEBIAN_RELEASE` (`trixie` or `bookworm`).

| Target or service | Command or profile | Contents and defaults |
|---|---|---|
| Standard Docker image | `docker build -t sparkles .` | Release `sparkles-server` with embedded UI (~430 MB). |
| OCR Docker image | `docker build --target ocr -t sparkles:ocr .` | Adds `pdf-ocr`, PDFium (`PDFIUM_LIB_PATH`), and ONNX Runtime (`ORT_DYLIB_PATH`). |
| Nix OCI images | `nix build .#image` / `nix build .#image-ocr` | Streamable OCI tarballs with `sparkles server ready` health checks. |
| Compose `sparkles` | default profile | Binds `127.0.0.1:${SPARKLES_PORT:-3030}:3030`, `stop_grace_period: 30s`, `/api/v1/server/ready` check every 30 s. |
| Compose `sparkles-ocr` | `ocr` profile | Mounts `./ocr-models:/ocr-models:ro` on the shared data volume (stop `sparkles` first). |
| Compose `models-pull` | `models-pull` profile | One-shot `sparkles ai models pull` into `sparkles-models`. |

### Kubernetes (Helm)

[Helm and Kustomize](../../deploy/README.md#container-storage-and-upgrades) mount
the writable volume at `/var/lib/sparkles`. Both use the same `catalog` child
as Compose. A volume with an existing catalog at its root needs migration.

`deploy/helm/sparkles` deploys a single-replica `StatefulSet` with a `ReadWriteOnce` PVC
and hardened pod security (`runAsNonRoot: true`, uid/gid `10001`,
`readOnlyRootFilesystem: true`, `capabilities.drop: [ALL]`).

| Value key | Default | Purpose |
|---|---|---|
| `image.repository`, `image.tag`, `image.pullPolicy` | `sparkles`, `appVersion`, `IfNotPresent` | Container image reference. |
| `server.port`, `server.logFormat`, `server.logLevel` | unset, `json`, `""` | The listener uses the inline port or 3030. The other values set the log format and filter. |
| `server.shutdownGrace`, `terminationGracePeriodSeconds` | unset, `40` | Allow at least five seconds beyond the shutdown grace for cancellation. |
| `server.allowOpenNetwork`, `server.publicHosts`, `server.clusterDomain` | `false`, `[]`, `cluster.local` | Requires either `auth.enabled: true` or `allowOpenNetwork: true`. |
| `server.watchConfig`, `restartOnConfigChange` | unset, `false` | The unified document controls live reload unless the chart selects a watch setting. A checksum change can trigger a pod rollout. |
| `auth.*`, `backup.*` | disabled | Configures `--auth-config` and `--backup-config` via inline Secret or existing Secret/ConfigMap. |
| `settings`, `rateLimits`, `models.*`, `ocr.*` | empty / disabled | Renders ConfigMaps/Secrets for `--settings`, `--rate-limit-config`, model delivery, and OCR image switching. |
| `config`, `existingConfigMap`, `configKeys` | unset | The chart renders public JSON or selects external files for the unified document, settings, models and rate limits. |
| `secretsKey`, `backup.repositoryKeys` | unset | A Secret supplies the sealing key file. Repository keys reach the server through environment variables. |
| `server.lockConfig`, `server.readOnly`, `server.outboundAllow`, `bolt.enabled` | disabled | The chart exposes configuration locking, read-only mode, outbound destinations and a separate Bolt port. |
| `persistence.*`, `resources`, `tmp` | `20Gi` RWO `Retain`, `500m`/`1Gi` requested | The server writes to its PVC and a temporary `emptyDir`. |
| `probes.startup`, `probes.readiness`, `probes.liveness` | `/api/v1/server/live` (5 s), `/api/v1/server/ready` (10 s), `/api/v1/server/live` (30 s) | Health probes; set `probes.scheme: HTTPS` when `--tls-cert` is enabled. |

### NixOS and Home Manager

`nixosModules.default` defines `services.sparkles` with state in `/var/lib/sparkles`.
`homeModules.default` defines `programs.sparkles` for CLI binaries and user configs.

| Module option | Default | Behaviour |
|---|---|---|
| `config`, `configFile`, `configFiles`, `lockConfig`, `secretsKey` | unset | Both modules accept unified declarations and external key references. Home Manager supplies an optional `sparkles-serve` launcher. |
| `services.sparkles.boltBind` | `null` | A non-loopback Bolt address requires authentication or explicit consent. `openFirewall` includes that port. |
| `services.sparkles.gitSyncRoot`, `gitSyncDatasetRoot`, `spillDir` | unset | Git fetches and spill files have writable paths under systemd. The module creates the spill directory. |
| `services.sparkles.textDicts`, `sourceFileRoot`, `geoGrids`, `geoCrs`, `segmentTierConfig` | unset | The service mounts dictionary, source, geospatial and tiering inputs read-only. |
| `services.sparkles.pdfOcrModels`, `pdfiumLib`, `onnxruntimeLib` | unset | OCR uses read-only model and library paths and a 4096 MiB conversion limit. |
| `services.sparkles.enable`, `installCli` | `false`, `true` | Runs the hardened systemd unit and installs `sparkles` on PATH. |
| `services.sparkles.listenAddress`, `port`, `openFirewall`, `unixSocket` | `127.0.0.1`, `3030`, `false`, `null` | Non-loopback bind asserts `auth.configFile` or `allowOpenNetwork = true`. |
| `services.sparkles.datasets.<name>` | `{}` | Declares persistent, `mem`, or `path` datasets (`409 declared-dataset` on HTTP delete). |
| `services.sparkles.auth.configFile`, `tls.certFile`, `tls.keyFile`, `secretsKeyFile` | `null` | Secret paths reloaded on SIGHUP; sealing key passed via systemd `LoadCredential`. |
| `services.sparkles.nginx.*` | disabled | Streaming nginx virtual host (`clientMaxBodySize = "4g"`) with trusted `X-Forwarded-For`. |
| `services.sparkles.settings.*`, `models.*`, `backup.*`, `mcp.*`, `metrics.*`, `compaction.*` | defaults | Declarative `/etc/sparkles/settings.json`, models, backups, MCP, metrics, and auto-compaction. |
| `programs.sparkles.enable`, `server`, `memory.*`, `backup.settings`, `fmt.settings` | disabled | Installs CLI, completions, man pages, `memory.toml`, `backup.toml`, and `~/.sparklesfmt.toml`. |

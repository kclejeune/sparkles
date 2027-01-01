---
description: Layer startup flags, locked settings files, sealed secrets, live reloads, memory profiles, and disk spill budgets for Sparkles.
---

# Configuration and sizing

Sparkles layers startup flags, environment variables, unified version 1 JSONC or YAML
configuration documents, and per-dataset runtime settings stored inside the data
directory. Explicit flags override environment values, which override config files, and
`pinned` fields reject conflicting overrides. Check effective limits with `--dry-run`
before serving traffic.

```mermaid
flowchart TD
    flags["Flags and env vars (restart)"] --> merge["Startup merge"]
    file["Shared settings file (defaults + locks)"] --> merge
    ds["Per-dataset runtime settings (HTTP API)"] --> merge
    merge --> srv["Running server (live reloadable files)"]
```

## Configuration layers and live reloads

Startup flags and environment variables set host-level ceilings and require a restart to
change. A shared settings file sets cross-dataset defaults and locks selected fields so
dataset administrators cannot override them at runtime. Per-dataset settings live inside
the data directory and update live over HTTP or through the Web UI.

### Composing configuration files

Repeated `--config` flags and nested `include` files can each add names to
`instances`, `settings.datasets`, `settings.defaults.prefixes`, `models.providers`,
`sources.registries` and `connections.connections`. Each name belongs to one file.
A second definition fails even when the two values match. The error identifies
the key and both files. Include paths, embedded instance directories and dashboard
directories resolve relative to the file that declares them.

For example, a root file can include a team's prefixes and declare its own.

```yaml
version: 1
include: [team/common.yaml]
settings:
  defaults:
    prefixes:
      local: https://example.org/local/
```

The included file `team/common.yaml` adds a second prefix.

```yaml
version: 1
settings:
  defaults:
    prefixes:
      team: https://example.org/team/
```

The top-level `datasets` list declares stores and stays in one file. The
`settings.datasets` map declares settings by dataset name. Lists such as
`pinned`, `settings.server.locked` and the
[dashboard directories](../reference/configuration.md#dashboard-directories) also stay
in one file. A file reference
and an inline object for the same section conflict.

### Published workbenches

A deployment advertises only the remote [instances](../reference/configuration.md#named-instances)
listed in `web.publish`. This standalone document also works as the value of
`config` in the Helm chart. Helm mounts it as `sparkles.json`.

```yaml
version: 1
instances:
  qa:
    kind: remote
    environment: staging
    url: https://qa.example.org/graphs
web:
  name: east
  environment: prod
  publish: [qa]
```

Selecting `qa` opens `https://qa.example.org/graphs/ui/` without forwarding
credentials, query parameters or a referrer. Each host handles login and
logout independently. A reciprocal entry provides a return link.

Every workbench requires a distinct HTTPS hostname. Browsers share cookies
across ports under RFC 6265 section 8.5. Sparkles rejects loopback, duplicate
hosts and matches against the auth file's `server.public_url`. Without that
setting it omits matches against the request host and logs a warning.
Invalid reloads retain the previous list.

All [server information](../API.md#server) callers see published names and URLs.
Published prefixes and `server.public_url` must omit `/ui` segments and the
characters `;` and `=`, even when percent-encoded.

The ingress preserves the host, strips the request prefix and restores it
on redirects to `/ui/`. For OIDC on `qa`, set `server.public_url` to
`https://qa.example.org/graphs` in its auth file. [OIDC redirects](../API.md#configuration)
already include the prefix.

### Dry-run verification

Print the resolved JSON deployment plan for a host, including computed memory profile,
cache caps, shared query pool, and disk limits, without binding a socket or writing files:

```sh
sparkles serve --data-dir /var/lib/sparkles --dry-run
```

Validate a unified configuration document offline in CI before deploying it with `--config`:

```sh
sparkles config check --config sparkles.json
sparkles config show --effective --config sparkles.json
```

To reject all runtime HTTP configuration edits and token minting with HTTP `409 locked-by-config`
while keeping data queries, writes, sessions, and operational controls available, pass
`--lock-config` (or set `server.lockConfig: true`).

### Live reloads and runtime settings

On Unix hosts, Sparkles polls reloadable configuration files every two seconds (following
symlinks so updated Kubernetes ConfigMap and Secret volumes take effect) and reloads on
`SIGHUP`. Reloadable files include settings, model config, auth, backup, rate limits,
replication, and peer rosters. Pass `--watch-config=false` when orchestration rolls
processes on change instead. Invalid edits leave the active policy in place and log an
error; in-flight auth checks during a swap can return `503 authority-changed`.

Inspect and update runtime settings, model allowlists, and live memory headroom over HTTP
or in **Admin > Server** (`/ui/admin/server`):

```http
GET   /api/v1/server/settings
GET   /api/v1/datasets/{ds}/settings/{kind}
PATCH /api/v1/datasets/{ds}/settings/{kind}
GET   /api/v1/server/settings/models
PATCH /api/v1/server/settings/models
GET   /api/v1/server/memory
```

Send the current `ETag` in `If-Match` when updating settings so concurrent edits fail
instead of overwriting each other. Declared prefixes keep namespace expansion consistent
across the CLI, LSP, and Web UI and are never overwritten by RDF data loads.

![Server Models settings screen showing the model allowlist and per-model token, temperature, timeout, and pricing controls](../images/models-settings.png)

## Sealed secrets and key management

Runtime credentials stored through the server secrets API (such as remote model API keys)
live in `<data>/secrets/` with mode `0600`, sealed on disk before writing. No endpoint
returns or logs a secret value.

```http
GET    /api/v1/server/secrets
POST   /api/v1/server/secrets/rotate
PUT    /api/v1/server/secrets/{name}
DELETE /api/v1/server/secrets/{name}
```

Supply a 32-byte sealing key at startup with `--secrets-key` (from a file, environment
variable, systemd credential, or helper command) or through the systemd credential
`sparkles-secrets-key`. Without an explicit source, Sparkles generates `<data>/secrets.key`
(mode 0400) on first secret write and seals any plaintext secret files found at startup.

[Save a recovery kit](../USAGE.md#saving-a-recovery-kit) before retiring a generated key.
An external [JSON key ring](../USAGE.md#rotating-the-sealing-key-online) supports
online rotation and recovery of older backups. A group-readable mount needs mode
0440 and the service's effective GID.

To keep runtime values as plaintext files without sealing, pass `--secrets-key none`.

- **Missing key fails startup:** keep an offline copy of `secrets.key` or your key source,
  because the server refuses to start when sealed secrets exist without the matching key.
- **Backup exclusions:** dataset backups omit sealed secrets and `secrets.key`; whole-server
  backups include sealed secrets while omitting `secrets.key` so archives stay unreadable
  without the key.
- **Scope of sealing:** sealing covers stored runtime credentials only; RDF indexes,
  vocabularies, and WAL files rely on host disk encryption.

## Sizing and scale

Sparkles trades resident memory for query speed through decoded-block caches while bounding
execution with a shared query memory pool and external disk spill. Both built-in profiles
(`default` and `small`) cap all automatic caches combined within 25% of startup memory (the
lower of physical RAM and Linux cgroup limits, assuming 512 MiB when unreadable).

| Automatic ceiling | `default` profile | `small` profile |
|---|---:|---:|
| Block cache | 1,024 MiB | 256 MiB |
| Result cache | 256 MiB | 64 MiB |
| SERVICE cache | 64 MiB | 16 MiB |
| History cache | 512 MiB | 128 MiB |
| Derived-table cache | 256 MiB | 64 MiB |
| Single-query memory | 8,192 MiB | 1,024 MiB |
| Shared query pool | Half left after caches | Same, capped at 2,048 MiB |

Vector indexes, spatial indexes, and loaded local embedding models add memory outside the
query pool. Set explicit vector and spatial budgets (`--vector-memory-mb`, `--geo-mb`) on
small hosts so resident memory stays inside container limits.

### Published scale measurements

Benchmark runs measure one workload on a dedicated host and are not production SLAs. On
the reference Intel Core i5-13500 benchmark host (16 GiB RAM, NVMe SSD), full English
DBpedia (1.01B distinct triples, 205.9M terms) ran inside a 14 GiB cap with no swap and
a 12 GiB Sparkles query budget (8 GiB in earlier peer baselines). Sparkles built a 25.8 GiB
index (versus 33.4 GiB for QLever and 69.7 GiB for Fluree) and served 1,180 q/s on
`entity-facts-1` at 16 clients ([DBpedia results](../benchmarks/dbpedia/RESULTS.md)).
Peak RSS reached 5,723 MiB and post-run server RSS was 4,286 MiB because `mmap` counts
reclaimable file pages, whereas QLever's `pread` at 1,426 MiB excludes them.

On the same host with the 10.5M-triple synthetic set (378 MiB working set), a 256 MiB
block cache matched 1,024 MiB (237 q/s and 1,056 ms sum of 28 query means versus 234 q/s
and 1,058 ms). Disabling the cache dropped throughput to 127 q/s and raised the sum of
28 query means to 3,548 ms ([Memory and disk results](../benchmarks/memory/RESULTS.md)).

### Disk spill and capacity errors

Streamed sorts, groupings, distinct operations, and joins spill excess state to local
non-tmpfs storage configured with `--spill-dir`. Set `--spill` to `encrypted` for
per-process in-memory spill keys or `off` to keep intermediate query data off disk.

Spill files, staged uploads, local backups, restores, and bulk writes share per-filesystem
space reservations respecting `--min-free-disk-mb` (default 1,024 MiB).

Diagnose capacity responses using the HTTP status and the live memory endpoint:

- **`503` with `Retry-After`:** shared query pool is full; check live headroom or tune
  `--query-admission-wait`.
- **`503 write-backpressure`:** write queue is saturated or another update overlaps; wait
  `Retry-After` and resend.
- **`507` on query:** per-query row, response byte, memory, or spill budget exhausted
  (named in the error body).
- **`507` on write:** free disk reserve or dataset quota reached; inspect usage with
  `config show quota`.

Check computed limits for a smaller profile before restarting:

```sh
sparkles serve --data-dir /var/lib/sparkles --memory-profile small --dry-run
```

## Reference

- **All flags and schemas:** [Config, flags, and environment](../reference/configuration.md)
  documents every `serve` flag, environment variable, and JSON settings schema.
- **Browser administration:** [Datasets, branches, and admin](../features/ui-datasets-and-admin.md)
  covers the Server, Models, and Storage UI screens.
- **Network security:** [Access control and security](access-control.md) sets up
  authentication, TLS, and grant rules.

---
description: Configure server defaults, dataset settings, declared prefixes, sealed secrets, notifications and live reloads.
---

# Configuration

Sparkles layers server flags, environment variables, a shared settings file and per-dataset
settings stored inside the data directory. Resolve and inspect the effective limits before
opening production traffic.

```mermaid
flowchart TD
    env["Flags and env vars (restart)"] --> merge["Startup merge"]
    file["--settings (Locked defaults and overrides)"] --> merge
    ds["Per-dataset settings (API)"] --> merge
    merge --> srv["Running server (reloadable files)"]
```

## Startup and reloads

### Dry run verification

Run a dry run before starting a new configuration to print the memory profile, cache caps,
query pool and disk limits that the host produces.

```sh
sparkles serve --data /var/lib/sparkles --dry-run
```

On a running server, inspect `/$/server/memory` for the startup sizing estimate and
current headroom.

### Reloading configuration

On Unix hosts, Sparkles polls reloadable configuration files (such as authentication and
settings) every two seconds by default and reloads them on `SIGHUP`. Pass
`--watch-config=false` when orchestration handles restarts explicitly. Flags and
environment variables require a process restart; dataset settings update through the API.

- **TLS certificates:** checked once a minute on their own timer and reloaded on `SIGHUP`
  without dropping the listener.
- **Authentication files:** invalid changes keep the previous policy active and log an
  error; in-flight checks affected by a policy swap can receive `503 authority-changed`.
- **Kubernetes ConfigMaps:** keep `restartOnConfigChange: false` for live reload, or turn
  it on to roll pods through checksum annotations.

## Layered settings

### Server defaults and locking

Passing a settings file at startup supplies defaults for every dataset and can lock
selected fields so dataset administrators cannot override them. Check a settings file in
CI before deploying it.

```sh
sparkles settings check settings.json
sparkles serve --data /var/lib/sparkles --settings settings.json
```

Read a dataset's effective settings through `/$/settings/{ds}/{kind}` and update them
with an `If-Match` header so concurrent edits do not overwrite each other. See
[API settings](../API.md#settings) for each settings kind.

### Declared prefixes

Declared prefixes provide consistent namespace expansion across CLI commands, the
language server and the web UI. Data loads never overwrite declared prefixes, keeping
shared vocabularies stable across re-imports. See
[declared prefixes](../USAGE.md#declared-prefixes) for configuration details.

### Global model settings

Manage model provider allowlists, token budgets and rate limits through the global
settings command or the Server Models page in the web UI.

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output, and pricing cards.](../images/models-settings.png)

```sh
sparkles settings --global show
```

See [server settings](../API.md#server-settings) and
[runtime model configuration](../USAGE.md#changing-models-and-keys-at-runtime) for schema
fields.

## Secrets and keys

Secrets entered at runtime, such as model API keys, are sealed on disk using a key
supplied by `--secrets-key`, a systemd credential or the data directory. Keep an
independent offline copy of that key.

- **Missing key:** the server refuses to start if sealed secrets exist without the key.
- **Dataset backups:** omit both sealed secrets and the sealing key.
- **Server backups:** include sealed secrets, omitting the sealing key.

Sealing protects stored credentials only. Live RDF indexes, vocabularies and write-ahead
logs rely on host disk encryption.

## Notifications and watches

Operators receive alerts for backup failures, garbage collection errors, stale reviews and
exhausted token budgets through webhook, ntfy and email channels. Each channel keeps its
own retry queue so one unreachable endpoint does not stall the others.

Watches send email digests to verified addresses when commits touch a chosen entity or
ontology subtree. See [sending notifications](../USAGE.md#sending-notifications),
[notifications API](../API.md#notifications) and [watches API](../API.md#watches).

## Next steps

- [Access control](access-control.md) sets authentication, TLS and grant rules.
- [Sizing and scale](sizing.md) tunes memory profiles, query pools and disk spill.
- [Deployment reference](../reference/deployment.md) lists every flag and environment
  variable.

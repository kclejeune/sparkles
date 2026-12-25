---
description: Configure server defaults, dataset settings, declared prefixes, sealed secrets, notifications and live reloads.
---

# Configuration

Sparkles layers startup flags, environment variables, a shared settings file and
per-dataset settings inside the data directory. Verify effective limits before serving
production traffic.

```mermaid
flowchart TD
    env["Flags and env vars (restart)"] --> merge["Startup merge"]
    file["--settings (Locked defaults and overrides)"] --> merge
    ds["Per-dataset settings (API)"] --> merge
    merge --> srv["Running server (reloadable files)"]
```

## Startup and reloads

### Dry run verification

Print the computed memory profile, cache caps, query pool and disk limits for a host
before starting traffic.

```sh
sparkles serve --data /var/lib/sparkles --dry-run
```

Inspect `/$/server/memory` on a running server for live headroom against startup estimates.

### Reloading configuration

On Unix hosts, Sparkles polls reloadable files (auth and settings) every two seconds and
reloads on `SIGHUP`. Pass `--watch-config=false` when orchestration manages restarts.
Flags and environment variables need a restart; dataset settings update through the API.

- **TLS certificates:** polled once a minute and reloaded on `SIGHUP` without dropping
  the listener.
- **Authentication files:** invalid edits keep the prior policy active and log an error;
  in-flight checks during a swap can return `503 authority-changed`.
- **Kubernetes ConfigMaps:** keep `restartOnConfigChange: false` for live reload or
  enable it to roll pods via checksum annotations.

## Layered settings

### Server defaults and locking

A startup settings file sets defaults for all datasets and locks selected fields against
dataset-admin overrides. Validate the file in CI before deploying.

```sh
sparkles settings check settings.json
sparkles serve --data /var/lib/sparkles --settings settings.json
```

Read effective settings via `/$/settings/{ds}/{kind}` and update with `If-Match` to
prevent lost edits ([settings API](../API.md#settings)).

### Declared prefixes

Declared prefixes keep namespace expansion consistent across CLI, LSP and web UI, and data
loads never overwrite them ([declared prefixes](../USAGE.md#declared-prefixes)).

### Global model settings

Manage provider allowlists, token budgets and rate limits via the CLI or Server Models UI
([server settings](../API.md#server-settings),
[runtime models](../USAGE.md#changing-models-and-keys-at-runtime)).

![Server Models configuration form showing a reorderable allowlist of three models and typed per-model token, temperature, timeout, structured-output, and pricing cards.](../images/models-settings.png)

```sh
sparkles settings --global show
```

## Secrets and keys

Runtime secrets such as model API keys are sealed on disk using `--secrets-key`, a systemd
credential or a data-directory key. Keep an offline copy of the sealing key.

- **Missing key:** startup fails if sealed secrets exist without the key.
- **Dataset backups:** omit sealed secrets and the sealing key.
- **Server backups:** include sealed secrets, omitting the sealing key.

Sealing covers stored credentials only; live RDF indexes, vocabularies and WAL files rely
on host disk encryption.

## Notifications and watches

Webhook, ntfy and email channels alert on backup failures, GC errors, stale reviews and
exhausted token budgets, each with its own retry queue. Watches send email digests when
commits touch chosen entities or ontology subtrees. See
[notifications](../USAGE.md#sending-notifications),
[notifications API](../API.md#notifications) and [watches API](../API.md#watches).

## Next steps

- [Access control](access-control.md) sets authentication, TLS and grant rules.
- [Sizing and scale](sizing.md) tunes memory profiles, query pools and disk spill.
- [Deployment reference](../reference/deployment.md) lists all flags and environment
  variables.

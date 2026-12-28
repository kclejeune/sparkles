# Deployment plans

`sparkles serve --config FILE --dry-run` prints a version 1 JSON plan. The
same compiler runs at startup. A dry run reads configuration, resolves settings
and checks local model manifests without binding sockets, creating data
directories, taking writer locks or installing Fuseki files. The `skipped` list
identifies checks that need a live server or access to stored data.

The [example](deployment.json) uses a wildcard listener. It needs authentication
or explicit consent to serve every client on the network.

```sh
sparkles serve --config deploy/deployment.json --dry-run --allow-open-network
```

Every document requires `version: 1`. The [configuration guide](../docs/USAGE.md#deployment-limits)
covers JSONC, YAML, includes, file references and inline sections. In addition to the [limits](#server-limits), the server fields are
`host`, `port`, `data`, `watchConfig`, `readOnly`, `readiness`,
`settings`, `authConfig`, `backupConfig`, `segmentTierConfig`, `rateLimitConfig`,
`replicationConfig`, `modelConfig` and `fusekiConfig`. Durations are in seconds. Readiness accepts
`degraded`, `ignoreFailed` or `requireAll`. Include paths use the directory of the including file.
Other relative paths use the working directory, as they do on the command line.

Explicit flags take precedence over environment values, followed by deployment
values and defaults. For example, `--port` overrides `SPARKLES_PORT`, which
overrides `server.port`. The `pinned` array names declared server fields whose
values must agree with any override. The plan reports the source of each setting
in `provenance`. The memory section distinguishes selected sizes on this host
from explicit overrides. Secret values and secret source names stay out of the
plan. The server resolves the credentials it needs at runtime.

Each dataset has a unique `name` and either `"storage": "memory"` or
`"storage": {"persistent": "/var/lib/sparkles/catalog/example"}`. Optional `text`, `geo` and `guard`
fields take `"default"` or `{"file": "/etc/sparkles/plan/example.json"}`.
A default guard checks an existing guard at startup. Fuseki conversion contributes
datasets to the same plan. Conflicting definitions and duplicate writer paths
fail validation.

## Server limits

The following optional fields belong to `server` in version 1. The
[serve options](../docs/USAGE.md#serve-options) give the units, defaults and
zero values. A build without reasoning rejects `reasonThreads` and
`derivedTableCacheMb`. The formatting limits require formatting support and
`backupMaxTasks` requires backup support.

- Deadlines include `timeout`, `updateTimeout`, `maxTimeout`, `streamIdleTimeout`,
  `streamTransferTimeout`, `shutdownGrace` and `queryAdmissionWait`.
- Requests and results use `maxRows`, `maxRowsProduced`, `maxResultMb`,
  `maxExportMb`, `maxQueryBodyMb`, `maxUpdateBodyMb`, `maxAdminBodyMb`,
  `maxUploadMb` and `maxDecompressedMb`.
- Memory and spill use `memoryProfile`, `queryMemoryMb`, `totalQueryMemoryMb`,
  `cacheMb`, `resultCacheMb`, `serviceCacheMb`, `historyCacheMb`,
  `derivedTableCacheMb`, `serviceCacheDiskMb`, `spillMaxMb` and `querySpillMb`.
- Storage uses `minFreeDiskMb`, `maxDatasetMb`, `maxMemDatasetMb`, `changeLogMb`,
  `historyMaxGenerations`, `maxSnapshots`, `maxBranches`, `maxBranchDepth`,
  `maxPrefixes` and `patternMemoryMb`.
- Background work uses `maxTasks`, `maxClones`, `backupMaxTasks`, `openThreads`,
  `idleUnload` and `metricsMaxDatasets`. Views use `maxLiveQueries`,
  `maxLiveQueriesPerPrincipal`, `viewThreads`, `viewPassTimeout` and `viewsMemoryMb`.
- Reasoning and schema reads use `classifyMemoryMb`, `maxOntologyTriples`,
  `reasonMaxDerived`, `reasonMaxInferred`, `reasonCacheTriples`, `reasonThreads`
  and `schemaMaxEntries`. Formatting uses `formatMaxMb`, `formatMemoryMb` and
  `formatTimeout`.
- Search and graph algorithms use `geoMb`, `geoOpVertices`, `vectorMemoryMb`,
  `algoThreads`, `algoMaxThreadsPerCall`, `algoCacheMb` and `algoExactBetweennessMax`.

## Package rendering

The renderer runs the compiler once with the supplied deployment. The three
outputs refer to the original file so the server checks it again at every start.
The following example is suitable for an isolated network. The Helm Service and
the NixOS listener accept traffic from reachable hosts.

```sh
mkdir -p plan
cp deploy/deployment.json plan/deployment.json
python3 deploy/render.py plan/deployment.json --allow-open-network > packages.json
jq .compose packages.json > compose.json
jq .helm packages.json > values.json
jq .nix packages.json > service.json
docker compose -f compose.json config
helm template example deploy/helm/sparkles -f values.json
```

Compose publishes only on loopback and mounts the adjacent `plan` directory.
Select the desired server variant with `--image`. A single service owns the
data volume. The catalog lock also excludes another writer across restarts.
Helm expects an existing ConfigMap named `sparkles-plan` containing
`deployment.json` and its referenced configuration files. NixOS imports
`nix/module.nix` and sets `services.sparkles = builtins.fromJSON (builtins.readFile
./service.json);`. The NixOS readiness check runs with
`systemctl start sparkles-ready.service`.

Portable deployments use one TCP listener on `0.0.0.0` with a fixed port, whole
seconds for the timeout and shutdown grace, and `/var/lib/sparkles/catalog` for persistent storage.
Mount the deployment and configuration files under `/etc/sparkles/plan` on
each target. For authenticated service, set `authConfig` to
`/etc/sparkles/auth/auth.toml` and omit `--allow-open-network`. Compose mounts
`./auth` there and Helm uses the `auth.toml` key of the `sparkles-auth` Secret.
The rendering host must have the same referenced files at those paths. Keep
credentials outside the Nix store. The renderer ignores the rendering host's
`SPARKLES_*` variables. Each server computes unset memory budgets on its own host.

Run `python3 deploy/test-parity.py --sparkles /path/to/sparkles` with Helm, yq
and Nixpkgs available to check the rendered packages. Listener changes require
a fresh render and restart. The watch setting controls reloads of the referenced
policy files. A failed generation leaves the previous policies in effect.

## Container storage and upgrades

The [Compose stack](../compose.yaml), [Helm chart](helm/sparkles/README.md) and
[Kustomize base](kustomize/base/kustomization.yaml) mount the data volume at
`/var/lib/sparkles`. Sparkles writes its registry and databases in the `catalog`
child. Whole-server restore needs an absent target and a writable parent on the
same filesystem so the final rename is atomic. Stop the writer before restoring.
Leave filesystem entries such as `lost+found` at the volume root.

**Before upgrading an old volume**, stop the writer, snapshot the volume and
check its root for the previous catalog. A fresh child can otherwise look like
an empty server. Copy the old catalog, including hidden files and any generated
`secrets.key`, into `catalog` on a fresh volume. Preserve ownership and file
modes, update absolute paths in declarations and verify the datasets before
retiring the old volume. Compose and the Kubernetes init container refuse a
volume with an old root registry, database directory or generated key. The
check leaves the old files in place.

The Compose initializer grants UID and GID 10001 ownership of the volume root.
The server runs with a read-only root filesystem and a writable `/tmp`.
`SPARKLES_CONFIG_DIR` selects a directory mounted read-only at
`/etc/sparkles/config`. `SPARKLES_CONFIG_NAME` selects its JSONC or YAML entry
point. The [default document](config/sparkles.json) declares only a version.
Both Compose servers reserve the container listener at `0.0.0.0:3030` and the
catalog path. Keep those values consistent in the document. The document
controls the watch setting and shutdown grace. Set `SPARKLES_STOP_GRACE_PERIOD`
above the shutdown grace with at least five extra seconds for cancellation.
The default is 30 seconds.

The [locked override](compose.locked.yaml) removes open network access and
mounts the directory named by `SPARKLES_SECRET_DIR` read-only for either
server. The default directory is `/run/secrets/sparkles`.

Provision `auth.toml` and `ring.json` there with mode `0440` and group
10001. The service user needs search access on the directory. Directory
mounts preserve atomic file replacements. Keep the directory outside the
build context. Use an image with configuration locking and key ring support.

```sh
export SPARKLES_SECRET_DIR=/run/secrets/sparkles
docker compose -f compose.yaml -f deploy/compose.locked.yaml up -d sparkles
```

## Kustomize

The base targets the `default` namespace and expects the `auth.toml` key of
the `sparkles-auth` Secret. It includes the chart's startup, readiness and
liveness probes, service account, headless and client Services, and retained
single-writer claim. The public `sparkles.json` lives in the `sparkles`
ConfigMap. Keep credentials outside that map.

```sh
kubectl kustomize deploy/kustomize/base
kubectl kustomize deploy/kustomize/overlays/dev
kubectl kustomize deploy/kustomize/overlays/prod-locked
```

The `dev` overlay grants every reachable client administrative access and uses
ephemeral storage. Use it only in an isolated environment. `prod-locked` keeps
authentication and persistence, adds `--lock-config` and reads `ring.json` from
the `sparkles-ring` Secret. It requires a server image with configuration
locking and `ring-file:` support. Provision both Secrets before deployment.

`deploy/kustomize/generate.sh` regenerates the base from Helm with authentication
enabled and an empty version 1 document. Run `mise run test:packaging`
with Helm, yq, kubectl and Docker Compose to check drift, overlays, key delivery,
the catalog mount and rejection of invalid values.

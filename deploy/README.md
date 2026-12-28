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
`"storage": {"persistent": "/data/example"}`. Optional `text`, `geo` and `guard`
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
Helm expects an existing Secret named `sparkles-plan` containing
`deployment.json` and its referenced configuration files. NixOS imports
`nix/module.nix` and sets `services.sparkles = builtins.fromJSON (builtins.readFile
./service.json);`. The NixOS readiness check runs with
`systemctl start sparkles-ready.service`.

Portable deployments use one TCP listener on `0.0.0.0` with a fixed port, whole
seconds for the timeout and shutdown grace, and `/data` for persistent storage.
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

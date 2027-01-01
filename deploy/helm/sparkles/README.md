# Sparkles Helm chart

This chart runs the Sparkles server on Kubernetes as a StatefulSet with one pod and a
ReadWriteOnce data volume. Sparkles is a single writer on local disk, so the chart never
runs more than one replica. [docs/USAGE.md](../../../docs/USAGE.md#kubernetes-helm)
explains installation, configuration, model delivery, OCR, reloads, upgrades, backups and
sizing; this file summarizes the chart values.

Install the chart with a locally built server image and a values file. The chart refuses
to render unless authentication (`auth.enabled=true`) or open network access
(`server.allowOpenNetwork=true`) is explicitly selected.

```sh
helm install sparkles deploy/helm/sparkles -n sparkles --create-namespace \
  --set image.repository=registry.example.org/sparkles --set image.tag=0.1.1-rc.1 \
  -f my-values.yaml
```

## Configuration and storage

The data PVC mounts at `/var/lib/sparkles`. The server uses the `catalog` child
so a restore can stage a sibling and rename it atomically. Follow the
[volume migration procedure](../../README.md#container-storage-and-upgrades)
before upgrading a claim that holds data at its root. A read-only init
container checks the volume before startup. Custom images need a POSIX shell
at `/bin/sh` for this check.

An inline document can set the port, watch setting and shutdown grace. The
chart derives the pod and headless Service ports from the document and rejects
conflicting chart values. The pod requires host `0.0.0.0` and the catalog
path above. For an external document, match those settings and the pod port
in the file. Allow at least five seconds beyond the file's shutdown grace in
the pod termination budget. The pod disables Kubernetes service links so a
Service named `sparkles` cannot override the listener with a generated
`SPARKLES_PORT` value.

Public declarations require file paths for authentication, backup and
replication. Use named references such as `apiKey: {secret: gw}` for model
credentials. The chart checks credential fields before rendering the
ConfigMap. Inline provider endpoints, notification URLs and source catalog
URLs must omit queries and fragments. Use a named `urlSecret` for a webhook
URL that carries credentials.
Keep sensitive values out of arbitrary text, URLs and host headers.

`config` renders a version 1 document as `sparkles.json`. An external ConfigMap
mounts at `/etc/sparkles/plan`. The following example uses an external YAML
document, settings and two controller-managed Secrets.

```yaml
auth:
  enabled: true
  existingSecret: sparkles-auth
existingConfigMap: sparkles-plan
configKeys:
  config: sparkles.yaml
  settings: settings.json
server:
  lockConfig: true
secretsKey:
  existingSecret: sparkles-ring
  source: ring-file
  key: ring.json
backup:
  enabled: true
  existingConfigMap: sparkles-backup
  repositoryKeys:
    BACKUP_KEY: {secretName: sparkles-repository, key: master}
```

Use a server image that supports the selected flags. The sealing key mounts
read-only at `/run/secrets/sparkles/sealing` with mode `0440`. The pod's
`fsGroup` and the effective user and group must all be 10001. External Secrets Operator,
Vault or a CSI driver that syncs to a Kubernetes Secret can supply the file.
The server must support group-readable sealing keys. Repository key files
remain owner-only. In `backup.toml`, use `key = { source = "env", var = "BACKUP_KEY" }`
in the encryption key entry. Restart the pod after changing this environment
value. Keep key material out of chart values, ConfigMaps and the data volume.

## Values

| Key | Default | Description |
|---|---|---|
| `image.repository` | `ghcr.io/kclejeune/sparkles` | The release image mirror. Override this for a locally built image. |
| `image.tag` | the chart's appVersion | The image tag. |
| `image.pullPolicy` | `IfNotPresent` | |
| `imagePullSecrets` | `[]` | Pull secrets for private registries. |
| `serviceAccount.create` | `true` | Create a ServiceAccount. |
| `serviceAccount.name` | the full name | |
| `serviceAccount.automountServiceAccountToken` | `false` | The server never calls the Kubernetes API. |
| `podAnnotations`, `podLabels` | `{}` | |
| `podSecurityContext` | uid and gid 10001, non-root, `RuntimeDefault` seccomp | |
| `securityContext` | read-only root filesystem, no privilege escalation, all capabilities dropped | |
| `server.port` | unset | The pod listens on the inline port or 3030. |
| `server.logFormat` | `json` | `--log-format`. |
| `server.logLevel` | the server's default | `RUST_LOG`. |
| `server.shutdownGrace` | unset | The document sets the grace in seconds. The server defaults to 20. |
| `server.allowOpenNetwork` | `false` | Serve without authentication (`SPARKLES_ALLOW_OPEN_NETWORK=1`). |
| `server.publicHosts` | `[]` | More `--public-host` names. The Service names and the Ingress and HTTPRoute hosts are added on their own. |
| `server.clusterDomain` | `cluster.local` | The DNS domain of the Service names. |
| `server.watchConfig` | unset | A unified document controls reloads. Otherwise the chart watches mounted policies by default. |
| `server.lockConfig`, `server.readOnly` | `false` | Pass `--lock-config` and `--read-only` independently. |
| `server.outboundAllow` | `[]` | Each host or CIDR adds an `--outbound-allow` argument. |
| `bolt.enabled`, `bolt.port` | `false`, `7687` | Bind Bolt on the pod address and expose its port through both Services. |
| `bolt.defaultDataset`, `bolt.advertisedAddress` | `""` | Select the default database and advertised routing address. |
| `server.extraArgs` | `[]` | More `serve` arguments. |
| `server.extraEnv`, `server.extraEnvFrom` | `[]` | More environment for the server and the `pull` init container. |
| `terminationGracePeriodSeconds` | `40` | Allow at least five seconds beyond `server.shutdownGrace` for cancellation. |
| `restartOnConfigChange` | `false` | Restart the pod when the rendered ConfigMap or inline Secrets change. |
| `config`, `existingConfigMap` | `{}`, `""` | Provide a public version 1 document inline or name a ConfigMap. |
| `configKeys` | `config: sparkles.json` | Select external keys for `config`, `settings`, `rateLimits` and `models`. Clear `config` for sidecars alone. |
| `secretsKey.existingSecret`, `source`, `key` | `""`, `file`, `secrets.key` | Select a Secret and key for `--secrets-key` with source `file` or `ring-file`. |
| `settings` | `{}` | Declared dataset settings, rendered as `settings.json` (`--settings`). |
| `rateLimits` | `{}` | The rate-limit configuration, rendered as `rate-limits.json` (`--rate-limit-config`). |
| `models.config` | `{}` | The model configuration, rendered as `models.json` (`--model-config`). |
| `models.secrets` | `{}` | `NAME: {secretName, key}` entries, each passed as `--model-secret NAME=file:...` from a mounted Secret. |
| `models.delivery` | `none` | `none`, `download`, `pull`, `image` or `imageCopy`. Every value other than `none` needs a build with `sparkles ai models`. |
| `models.mountPath` | `/models` | Where the model store is mounted (`--models-dir`). |
| `models.manifest` | `{models: []}` | The manifest of `pull`, rendered as `models-manifest.json`. |
| `models.persistence.enabled` | `false` | A PVC of its own for the store. |
| `models.persistence.size` | `10Gi` | |
| `models.persistence.storageClass` | `""` | |
| `models.persistence.accessModes` | `[ReadWriteOnce]` | |
| `models.persistence.existingClaim` | `""` | |
| `models.image.reference` | `""` | The OCI image of `image` and `imageCopy`. |
| `models.image.pullPolicy` | `IfNotPresent` | |
| `models.image.path` | `/models` | The store's directory in that image. |
| `models.initResources` | `{}` | Resources of the `pull` and `imageCopy` init containers. |
| `ocr.enabled` | `false` | Run the OCR image and pass `--pdf-ocr-models`. |
| `ocr.image.repository` | `image.repository` | |
| `ocr.image.tag` | the server tag with `-ocr` | |
| `ocr.models.mountPath` | `/ocr-models` | |
| `ocr.models.existingClaim` | `""` | A PVC with the PP-OCR models. |
| `ocr.models.subPath` | `""` | Their directory in that PVC. |
| `ocr.models.imageReference` | `""` | Or an OCI image of them, mounted as an image volume. |
| `ocr.models.imagePullPolicy` | `IfNotPresent` | |
| `auth.enabled` | `false` | `--auth-config`. |
| `auth.config` | `""` | Inline TOML, rendered into a Secret. |
| `auth.existingSecret` | `""` | An existing Secret with the file. |
| `auth.existingConfigMap` | `""` | An existing ConfigMap with the file, for one without hashes. |
| `auth.key` | `auth.toml` | The key of the file. |
| `backup.repositoryKeys` | `{}` | Each environment name maps to an existing Secret through `secretName` and `key`. |
| `backup.enabled` | `false` | `--backup-config`. |
| `backup.config`, `backup.existingSecret`, `backup.existingConfigMap`, `backup.key` | | As for `auth`, with the key `backup.toml`. |
| `persistence.enabled` | `true` | The data on a PVC. Without it the data is in an emptyDir. |
| `persistence.accessModes` | `[ReadWriteOnce]` | |
| `persistence.size` | `20Gi` | |
| `persistence.storageClass` | `""` | |
| `persistence.existingClaim` | `""` | |
| `persistence.annotations` | `{}` | |
| `persistence.retentionPolicy` | `Retain` on delete and scale-down | |
| `tmp.sizeLimit`, `tmp.medium` | `""` | The emptyDir at `/tmp`, where large request bodies are spooled. |
| `service.type` | `ClusterIP` | |
| `service.port` | `3030` | |
| `service.annotations` | `{}` | |
| `ingress.enabled` | `false` | |
| `ingress.className`, `ingress.annotations`, `ingress.hosts`, `ingress.tls` | | |
| `httpRoute.enabled` | `false` | A Gateway API HTTPRoute. |
| `httpRoute.parentRefs`, `httpRoute.hostnames`, `httpRoute.rules`, `httpRoute.annotations` | | |
| `podDisruptionBudget.enabled` | `false` | |
| `podDisruptionBudget.maxUnavailable` | `0` | With one pod, this blocks node drains. |
| `resources` | requests 500m and 1Gi, no limit | |
| `probes.scheme` | `HTTP` | `HTTPS` with `--tls-cert`. |
| `probes.startup` | every 5 s, 360 failures | `GET /api/v1/server/live`, which answers once the process listens and before its datasets open. |
| `probes.readiness` | every 10 s, 3 failures | `GET /api/v1/server/ready`, which waits for the datasets and fails while one is failed unless `--ready-ignore-failed` is set. |
| `probes.liveness` | every 30 s, 4 failures | `GET /api/v1/server/live`. |
| `nodeSelector`, `tolerations`, `affinity` | | |
| `extraVolumes`, `extraVolumeMounts` | `[]` | Such as a backup directory. |

## Tests

`scripts/helm-template-test.sh` lints the chart with each `ci/*-values.yaml` file and
checks the rendered manifests. `scripts/helm-smoke.sh` installs the chart into a kind
cluster with a locally built image. It checks that the server reads both keys from a
mode `0440` ring and rejects an authenticated settings change with HTTP 409 and
`locked-by-config`. It also tests a SPARQL query and a ConfigMap reload without a restart.

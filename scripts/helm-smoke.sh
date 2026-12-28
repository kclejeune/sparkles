#!/usr/bin/env bash
# Install the Helm chart (deploy/helm/sparkles) into a kind cluster with a locally built
# image, and check that it serves: wait until the pod is ready, load data and run a SPARQL
# query through the Service, then change the settings ConfigMap and wait for the server to
# reload it through --watch-config, without a restart.
#
#   scripts/helm-smoke.sh [IMAGE]
#
# IMAGE defaults to sparkles:smoke, built from the Dockerfile unless SKIP_BUILD=1 says it
# exists. Needs docker, kind, kubectl, helm, curl and jq. KIND names the kind binary (default kind),
# and KIND_CLUSTER names the cluster (default sparkles-smoke). A cluster the script
# creates is deleted at the end unless KEEP_CLUSTER=1.
# The query goes through `kubectl port-forward` on SMOKE_PORT (default 48080).
set -euo pipefail

image=${1:-sparkles:smoke}
cluster=${KIND_CLUSTER:-sparkles-smoke}
port=${SMOKE_PORT:-48080}
ns=sparkles-smoke
release=smoke
root="$(cd "$(dirname "$0")/.." && pwd)"

kind=${KIND:-kind}
for tool in docker "$kind" kubectl helm curl jq; do
  command -v "$tool" > /dev/null || {
    echo "helm-smoke: $tool is not installed" >&2
    exit 2
  }
done

created=0
pf=""
cleanup() {
  if [[ -n $pf ]]; then kill "$pf" 2> /dev/null || true; fi
  if ((created)) && [[ -z ${KEEP_CLUSTER:-} ]]; then
    "$kind" delete cluster --name "$cluster" > /dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [[ -z ${SKIP_BUILD:-} ]]; then
  docker build -t "$image" "$root"
fi
if ! "$kind" get clusters 2> /dev/null | grep -qx "$cluster"; then
  "$kind" create cluster --name "$cluster" --wait 120s ${KIND_IMAGE:+--image "$KIND_IMAGE"}
  created=1
fi
kctx="kind-$cluster"
k() { kubectl --context "$kctx" -n "$ns" "$@"; }

"$kind" load docker-image "$image" --name "$cluster"
kubectl --context "$kctx" create namespace "$ns" --dry-run=client -o yaml |
  kubectl --context "$kctx" apply -f - > /dev/null

# Only the hash enters the auth Secret. Keep the ephemeral bearer out of
# chart values, command arguments and logs.
token=$(docker run --rm "$image" auth token create --offline --name smoke 2> /dev/null)
hash=$(printf '%s\n' "$token" | docker run --rm -i "$image" auth config hash --token)
k create secret generic smoke-auth --from-file=auth.toml=/dev/stdin --dry-run=client -o yaml << EOF |
version = 1
[[tokens]]
name = "smoke"
hash = "$hash"
server = ["server-admin"]
EOF
  k apply -f - > /dev/null

# Exercise env delivery without printing the repository key or projecting it
# as a group-readable file.
head -c 32 /dev/urandom | base64 | k create secret generic smoke-repo --from-file=master=/dev/stdin --dry-run=client -o yaml |
  k apply -f - > /dev/null

# Stream two fresh keys into the Secret. Both must appear in the server's
# fingerprint list, in addition to the primary being active.
{
  printf '{"format":1,"keys":["'
  od -An -v -tx1 -N32 /dev/urandom | tr -d ' \n'
  printf '","'
  od -An -v -tx1 -N32 /dev/urandom | tr -d ' \n'
  printf '"]}'
} | k create secret generic smoke-ring --from-file=ring.json=/dev/stdin --dry-run=client -o yaml |
  k apply -f - > /dev/null

authenticated() {
  printf 'header = "Authorization: Bearer %s"\n' "$token" | curl --config - -fsS "$@"
}

repo=${image%:*}
tag=${image##*:}
helm --kube-context "$kctx" upgrade --install "$release" "${SPARKLES_CHART:-$root/deploy/helm/sparkles}" \
  --namespace "$ns" \
  --set image.repository="$repo" --set image.tag="$tag" --set image.pullPolicy=Never \
  --set auth.enabled=true --set auth.existingSecret=smoke-auth \
  --set backup.repositoryKeys.BACKUP_KEY.secretName=smoke-repo --set backup.repositoryKeys.BACKUP_KEY.key=master \
  --set secretsKey.existingSecret=smoke-ring,secretsKey.source=ring-file,secretsKey.key=ring.json \
  --set config.version=1,server.lockConfig=true \
  --set persistence.size=1Gi \
  --set-json 'settings={"defaults":{"assistant":{"enabled":false}}}' \
  --wait --timeout 5m

pod="$release-sparkles-0"
k wait --for=condition=Ready "pod/$pod" --timeout=180s
echo "helm-smoke: $pod is ready"
# the root filesystem is read-only and the server runs as uid 10001
[[ $(k get pod "$pod" -o jsonpath='{.spec.containers[0].securityContext.readOnlyRootFilesystem}') == true ]]

k port-forward "svc/$release-sparkles" "$port:3030" > /dev/null 2>&1 &
pf=$!
base="http://127.0.0.1:$port"
for _ in $(seq 1 50); do
  curl -fsS "$base/api/v1/server/ready" > /dev/null 2>&1 && break
  sleep 0.2
done

# The image runs non-root. Check the projected file after kubelet applies fsGroup.
[[ $(k exec "$pod" -- stat -Lc '%a:%g' /etc/sparkles/auth/auth.toml) == 440:10001 ]]
[[ $(k exec "$pod" -- stat -Lc '%a:%g' /run/secrets/sparkles/sealing/ring.json) == 440:10001 ]]
authenticated "$base/api/v1/server/secrets" | jq -e '
  .keySourceType == "ring-file" and .keyExists and (.ringKeyIds | length == 2)
  and .activeKeyId == .ringKeyIds[0] and (.keyReloadRejected | not)
' > /dev/null
refusal=$(authenticated --no-fail -w '\n%{http_code}' -X PATCH "$base/api/v1/server/settings/models" \
  -H 'Content-Type: application/json' --data '{}')
[[ ${refusal##*$'\n'} == 409 ]]
jq -e '.code == "locked-by-config" and .scope == "models"' <<< "${refusal%$'\n'*}" > /dev/null
echo "helm-smoke: 0440 external ring loaded and locked configuration rejected PATCH with 409"
# shellcheck disable=SC2016 # Expansion belongs in the container.
k exec "$pod" -- sh -c 'test -n "$BACKUP_KEY" && test -d /var/lib/sparkles/catalog'
[[ $(curl -sS -o /dev/null -w '%{http_code}' -X POST "$base/api/v1/datasets" --data 'dbName=denied&dbType=tdb2') =~ ^40[13]$ ]]
authenticated -X POST "$base/api/v1/datasets" --data 'dbName=smoke&dbType=tdb2' > /dev/null
authenticated -X POST "$base/smoke/data" -H 'Content-Type: text/turtle' \
  --data-binary '<http://ex.org/a> <http://ex.org/p> "hello" .' > /dev/null
answer=$(authenticated "$base/smoke/sparql" -H 'Accept: application/sparql-results+json' \
  --data-urlencode 'query=SELECT ?o { ?s ?p ?o }')
grep -q '"hello"' <<< "$answer" || {
  echo "helm-smoke: unexpected query answer: $answer" >&2
  exit 1
}
echo "helm-smoke: SPARQL query answered"

# Check the effective setting on both sides of a ConfigMap update. The kubelet
# updates the projected volume within its sync period, usually about a minute.
settings="$base/api/v1/datasets/smoke/settings/assistant"
authenticated "$settings" | jq -e '.effective.enabled == false' > /dev/null
restarts=$(k get pod "$pod" -o jsonpath='{.status.containerStatuses[0].restartCount}')
k patch configmap "$release-sparkles" --type merge \
  -p '{"data":{"settings.json":"{\"defaults\":{\"assistant\":{\"enabled\":true}}}"}}' > /dev/null
for i in $(seq 1 120); do
  if authenticated "$settings" | jq -e '.effective.enabled == true' > /dev/null; then
    echo "helm-smoke: settings reloaded after the ConfigMap change (${i}x2 s)"
    break
  fi
  if ((i == 120)); then
    echo "helm-smoke: no reload within 4 minutes" >&2
    k logs "$pod" -c sparkles | tail -20 >&2
    exit 1
  fi
  sleep 2
done
k logs "$pod" -c sparkles | grep -q 'configuration changed' || {
  echo "helm-smoke: the reload did not come from --watch-config" >&2
  exit 1
}
[[ $(k get pod "$pod" -o jsonpath='{.status.containerStatuses[0].restartCount}') == "$restarts" ]] || {
  echo "helm-smoke: the pod restarted" >&2
  exit 1
}
echo "helm-smoke: passed"

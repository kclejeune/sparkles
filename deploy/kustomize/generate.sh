#!/usr/bin/env bash
# Refresh the checked-in manifests or compare them with the packaged chart.
set -euo pipefail
cd "$(dirname "$0")"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
helm template sparkles ../helm/sparkles --namespace default \
  --set auth.enabled=true,auth.existingSecret=sparkles-auth,config.version=1 \
  --output-dir "$work" > /dev/null
for name in serviceaccount service configmap statefulset; do
  file="$work/sparkles/templates/$name.yaml"
  sed -i 's/managed-by: Helm/managed-by: Kustomize/;s/ *$//;${ /^$/d; }' "$file"
  if [[ ${1:-} == --check ]]; then
    diff -u "base/$name.yaml" "$file"
  else
    cp "$file" "base/$name.yaml"
  fi
done

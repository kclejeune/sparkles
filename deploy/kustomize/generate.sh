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
  file="$work/$name.yaml"
  # Helm 4 adds a blank line after each document. Keep it between
  # documents on both Helm 3 and 4, and omit it at the end of the file.
  awk '
    NR > 1 { print previous }
    NR > 1 && /^---$/ && previous != "" { print "" }
    {
      sub(/managed-by: Helm/, "managed-by: Kustomize")
      sub(/ *$/, "")
      previous = $0
    }
    END { if (previous != "") print previous }
  ' "$work/sparkles/templates/$name.yaml" > "$file"
  if [[ ${1:-} == --check ]]; then
    diff -u "base/$name.yaml" "$file"
  else
    cp "$file" "base/$name.yaml"
  fi
done

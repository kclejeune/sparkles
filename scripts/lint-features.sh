#!/usr/bin/env bash
# Clippy (warnings are errors) over the feature combinations that `mise run lint` does not
# build: the server with no optional feature, with each default feature on its own, and
# with the pairs whose code is shared (the MCP validation and format tools), and the
# library crates with their own features off. Code used only under some feature is gated
# on it, so an item that is dead without it fails here.
#
# Usage: scripts/lint-features.sh [extra cargo clippy args]
# `mise run lint:features`; every combination shares the workspace target directory.
set -euo pipefail

cd "$(dirname "$0")/.."

server=(
  ""
  reasoning
  ontology
  shacl
  shex
  text
  text-cjk-dict
  geo
  geo-epsg
  otel
  auth
  mcp
  memory
  backup
  fmt
  tls
  graphql
  cypher
  pdf
  pdf-ocr
  office
  embed-local
  mapping-sqlite
  mapping-parquet
  "reasoning,auth"
  "mcp,shacl"
  "mcp,shex"
  "mcp,fmt"
  "graphql,shacl"
)

failed=()
run() {
  local what="$1"
  shift
  echo "==> clippy $what" >&2
  if ! cargo clippy "$@" --no-default-features "${extra[@]}" -- -D warnings; then
    failed+=("$what")
  fi
}

extra=("$@")
run "sparkles-server [no features, bin]" -p sparkles-server --bin sparkles
for f in "${server[@]}"; do
  run "sparkles-cli and sparkles-server [${f:-no features}]" -p sparkles-cli -p sparkles-server --all-targets --features "$f"
done
run "sparkles-core [no features]" -p sparkles-core --all-targets
run "sparkles-geometry [no features]" -p sparkles-geometry --all-targets
run "sparkles-text [no features]" -p sparkles-text --all-targets
run "sparkles-mapping [no features]" -p sparkles-mapping --all-targets
run "sparkles-mapping [mapping-sqlite]" -p sparkles-mapping --all-targets --features mapping-sqlite
run "sparkles-mapping [mapping-parquet]" -p sparkles-mapping --all-targets --features mapping-parquet
run "sparkles [no features]" -p sparkles --all-targets
run "sparkles [ontology]" -p sparkles --all-targets --features ontology
run "sparkles-fmt [no features]" -p sparkles-fmt --all-targets
run "sparkles-openapi [no features]" -p sparkles-openapi --all-targets
run "sparkles-lsp [no features]" -p sparkles-lsp --all-targets
run "sparkles-runtime [no features]" -p sparkles-runtime --all-targets
run "sparkles-runtime [auth]" -p sparkles-runtime --all-targets --features auth
run "sparkles-runtime [backup]" -p sparkles-runtime --all-targets --features backup
run "sparkles-runtime [mcp]" -p sparkles-runtime --all-targets --features mcp
run "sparkles-http [no features]" -p sparkles-http --all-targets
run "sparkles-http [auth]" -p sparkles-http --all-targets --features auth
run "sparkles-http [backup]" -p sparkles-http --all-targets --features backup
run "sparkles-http [mcp]" -p sparkles-http --all-targets --features mcp
run "sparkles-mcp [no features]" -p sparkles-mcp --all-targets
run "sparkles-mcp [auth]" -p sparkles-mcp --all-targets --features auth
run "sparkles-mcp [backup]" -p sparkles-mcp --all-targets --features backup
run "sparkles-assist [no features]" -p sparkles-assist --all-targets
run "sparkles-assist [auth]" -p sparkles-assist --all-targets --features auth
run "sparkles-assist [backup]" -p sparkles-assist --all-targets --features backup
# the Rust client without its blocking facade
run "sparkles-client [no features]" -p sparkles-client --all-targets
# the library without a repository backend (its tests need the `fs` one)
run "sparkles-backup [no features, lib]" -p sparkles-backup --lib

if [ "${#failed[@]}" -gt 0 ]; then
  printf 'clippy failed for: %s\n' "${failed[@]}" >&2
  exit 1
fi

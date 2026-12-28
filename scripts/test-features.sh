#!/usr/bin/env bash
# Run the split server crates' unit and integration tests with the default features off and
# one optional feature set on, for each set in turn. The ordinary test run builds the
# workspace with its default features only, so a test that assumes a feature's routes,
# commands or flags (or their absence) passes there and fails here. `mise run
# lint:features` builds the feature matrix with Clippy but runs no test.
#
# Usage: scripts/test-features.sh [set...]
# Each set is a comma-separated feature list, or `none` for no feature. With no argument
# the sets are none, auth, reasoning+auth, mcp, memory, graphql and shacl. Every set
# runs even after an earlier one fails, a line for each set shows its result and time,
# and the exit status is non-zero when any set failed. The sets share the workspace
# target directory, so dependencies compile once, and CARGO_BUILD_JOBS limits the jobs as
# for any cargo run. The tests run under cargo-nextest when it is installed and under
# cargo test otherwise. Each set's output is in .artifacts/test-features/<set>.log.
# `mise run test:features`.
set -euo pipefail

cd "$(dirname "$0")/.."

sets=("$@")
[ ${#sets[@]} -gt 0 ] || sets=(none auth "reasoning,auth" mcp memory graphql shacl)

logs=.artifacts/test-features
mkdir -p "$logs"

# cargo-nextest when it is installed, as `mise run test` uses it: a test that hangs, such
# as one that waits for a connection its own build can never make, is stopped after the
# time that .config/nextest.toml allows instead of holding the run forever. Plain cargo
# test is the fallback.
if mbx nextest --version > /dev/null 2>&1; then
  runner=(mbx nextest run --no-fail-fast)
else
  runner=(mbx test --no-fail-fast)
fi

add_unique() {
  local -n arr=$1
  local item=$2
  local existing
  for existing in "${arr[@]}"; do
    [ "$existing" != "$item" ] || return 0
  done
  arr+=("$item")
}

# Build the package list and package-qualified feature list for a server feature set.
# `sparkles-mcp` unconditionally activates `sparkles-runtime/mcp`, so it is selected only
# when the set includes `mcp` or a feature that implies `mcp`.
build_selection() {
  local set_spec=$1
  selected_pkgs=(-p sparkles-openapi -p sparkles-lsp -p sparkles-runtime -p sparkles-http -p sparkles-cli -p sparkles-server)
  qualified_features=()
  local has_mcp=0

  if [ "$set_spec" = none ]; then
    return 0
  fi

  local IFS=,
  local raw_feats=()
  read -r -a raw_feats <<< "$set_spec"

  local f
  for f in "${raw_feats[@]}"; do
    case "$f" in
      mcp | memory | pdf | pdf-ocr | office) has_mcp=1 ;;
    esac
  done

  if [ "$has_mcp" -eq 1 ]; then
    selected_pkgs+=(-p sparkles-mcp -p sparkles-assist)
  fi

  for f in "${raw_feats[@]}"; do
    [ -n "$f" ] || continue
    add_unique qualified_features "sparkles-cli/$f"
    add_unique qualified_features "sparkles-server/$f"
    case "$f" in
      mapping-sqlite | mapping-parquet | reasoning | ontology | shacl | shex | text | text-cjk-dict | geo | geo-epsg | auth | tls | embed-local | backup | backup-encryption | fmt | graphql | cypher | mimalloc | otel | mcp)
        add_unique qualified_features "sparkles-runtime/$f"
        add_unique qualified_features "sparkles-http/$f"
        ;;
      memory)
        add_unique qualified_features "sparkles-runtime/mcp"
        add_unique qualified_features "sparkles-runtime/auth"
        add_unique qualified_features "sparkles-http/mcp"
        add_unique qualified_features "sparkles-http/auth"
        ;;
      pdf | pdf-ocr | office)
        add_unique qualified_features "sparkles-runtime/mcp"
        add_unique qualified_features "sparkles-http/mcp"
        ;;
    esac
    case "$f" in
      auth | memory)
        add_unique qualified_features "sparkles-lsp/auth"
        ;;
    esac
    if [ "$has_mcp" -eq 1 ]; then
      case "$f" in
        reasoning | ontology | shacl | shex | text | geo | otel | auth | backup | fmt | graphql | memory)
          add_unique qualified_features "sparkles-mcp/$f"
          add_unique qualified_features "sparkles-assist/$f"
          ;;
        pdf | pdf-ocr | office)
          add_unique qualified_features "sparkles-assist/$f"
          ;;
      esac
    fi
  done
}

check_no_runtime_mcp() {
  local label=$1
  shift
  local tree_out
  echo "==> verifying $label keeps sparkles-runtime/mcp off"
  if ! tree_out=$(mbx tree --locked -p sparkles-server --no-default-features "$@" -i sparkles-runtime 2>&1); then
    printf '%s\n' "$tree_out"
    echo "ERROR: mbx tree failed while checking $label"
    return 1
  fi
  if [[ "$tree_out" == *'sparkles-runtime feature "mcp"'* ]]; then
    printf '%s\n' "$tree_out"
    echo "ERROR: $label unexpectedly enabled sparkles-runtime/mcp"
    return 1
  fi
}

verify_minimal_none() {
  echo "==> mbx check --locked -p sparkles-server --no-default-features --bin sparkles"
  mbx check --locked -p sparkles-server --no-default-features --bin sparkles || return 1
  check_no_runtime_mcp "minimal sparkles-server binary graph" -e features,no-dev || return 1
  check_no_runtime_mcp "minimal sparkles-server dev-inclusive graph" -e features || return 1
}

results=()
failed=0
for s in "${sets[@]}"; do
  build_selection "$s"
  features=""
  if [ "${#qualified_features[@]}" -gt 0 ]; then
    features=$(
      IFS=,
      printf '%s' "${qualified_features[*]}"
    )
  fi
  log="$logs/${s//,/+}.log"
  echo "==> ${runner[*]} ${selected_pkgs[*]} [${features:-no features}]" >&2
  start=$SECONDS
  status=pass

  # For `none`, verify the minimal binary build and both normal and dev-inclusive feature
  # graphs so a missing direct dependency or dev-dep MCP leak fails this cell explicitly.
  if [ "$s" = none ]; then
    if ! verify_minimal_none 2>&1 | tee "$log" >&2; then
      status=FAIL
    fi
  else
    : > "$log"
  fi

  if [ "$status" = pass ]; then
    feature_args=()
    if [ -n "$features" ]; then
      feature_args=(--features "$features")
    fi
    # --lib and --tests build the unit-test binaries and integration tests of the selected
    # crates, and server integration tests run the binary built with the same features.
    if ! "${runner[@]}" "${selected_pkgs[@]}" --no-default-features "${feature_args[@]}" \
      --lib --tests 2>&1 | tee -a "$log" >&2; then
      status=FAIL
    fi
  fi

  if [ "$status" = FAIL ]; then
    failed=1
  fi
  results+=("$(printf '%-4s %5ds  %s' "$status" "$((SECONDS - start))" "$s")")
  if [ "$status" = FAIL ]; then
    grep -E '^test .* FAILED$|^ +(FAIL|TIMEOUT|SIGSEGV|SIGABRT) +\[' "$log" | sed 's/^/     /' >&2 || true
  fi
done

echo >&2
echo "Feature test summary" >&2
printf '%s\n' "${results[@]}" >&2
exit "$failed"

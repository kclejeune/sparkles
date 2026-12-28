#!/usr/bin/env bash
# Run under one mbx sparkles-task lease. Report every selected failure, even
# when the ordinary suite fails before nextest can write a report.
set -euo pipefail

status=0
run_check() {
  local name=$1 rc=0
  shift
  echo "::group::$name"
  "$@" || rc=$?
  echo "::endgroup::"
  if ((rc != 0)); then
    echo "::error::$name failed with status $rc"
    if ((status == 0)); then status=$rc; fi
  fi
}

reports=${RUNNER_TEMP:?}/reports
suite() {
  local label=$1 report=target/nextest/ci/junit.xml
  shift
  rm -f "$report"
  run_check "$label" mbx nextest run --locked --workspace --profile ci "$@"
  if [[ -f $report ]]; then
    mv "$report" "$reports/$label.xml"
  else
    echo "::error::$label produced no JUnit report"
    if ((status == 0)); then status=1; fi
  fi
}

if [[ $TESTS == true ]]; then
  mkdir "$reports"
  suite ordinary -E 'not group(=timing)'
  suite timing -E 'group(=timing)' --test-threads=1
fi
if [[ $DOCTESTS == true ]]; then
  run_check doctests mbx test --locked --workspace --doc --no-fail-fast
fi
if [[ $CLIPPY == true ]]; then
  run_check workspace mbx clippy --locked --workspace --all-targets -- -D warnings
  run_check wasm32 mbx clippy --locked -p sparkles-fmt-wasm --target wasm32-unknown-unknown -- -D warnings
  run_check wasm-runtime env CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
    mise exec node github:wasm-bindgen/wasm-bindgen@0.2.130 -- \
    mbx test --locked -p sparkles-fmt-wasm --target wasm32-unknown-unknown --test wasm_runtime
  for crate in sparkles-py sparkles-ffi sparkles-node; do
    for features in "" --no-default-features; do
      run_check "$crate $features" mbx clippy --locked --manifest-path "crates/$crate/Cargo.toml" \
        --target-dir target --all-targets ${features:+"$features"} -- -D warnings
    done
  done
fi

# shellcheck disable=SC2329 # Invoked by run_check.
pkcs11() {
  local log=$RUNNER_TEMP/pkcs11.log
  local -x SPARKLES_TEST_SOFTHSM=${SOFTHSM_LIB:-}
  test -r "$SPARKLES_TEST_SOFTHSM" || return 1
  mbx test --locked -p sparkles-tls --all-features --test pkcs11 -- --nocapture | tee "$log" || return 1
  # A filtered, ignored or empty test binary must fail too.
  grep -F 'verified SoftHSM CLI handshake and identity conflict' "$log"
}

# shellcheck disable=SC2329 # Invoked by run_check.
build_cli() {
  mbx build --locked -p sparkles-server --bin sparkles || return $?
  test -x "$SPARKLES_BIN" || return 1
  cli_ready=true
}

if [[ $TESTS == true ]]; then
  export SPARKLES_BIN="$PWD/target/debug/sparkles"
  cli_ready=true
  # A completed workspace test build includes the debug CLI. If neither
  # suite reached execution, never trust a binary left by an earlier run.
  if [[ ! -x $SPARKLES_BIN || (! -f $reports/ordinary.xml && ! -f $reports/timing.xml) ]]; then
    cli_ready=false
    run_check build-cli build_cli
  fi
  if [[ $cli_ready == true ]]; then
    run_check pkcs11 pkcs11
    run_check jena-clients env JAVA=java scripts/test-jena-clients.sh
  else
    echo "::error::pkcs11 blocked because the CLI build failed"
    echo "::error::jena-clients blocked because the CLI build failed"
  fi
fi
exit "$status"

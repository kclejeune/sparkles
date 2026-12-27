#!/usr/bin/env bash
# Build the JVM bindings' native library (crates/sparkles-ffi) with cargo and generate its
# Kotlin bindings with the crate's own uniffi-bindgen (`mise run jvm:native`). The Gradle
# build in jvm/ reads both: the library from target/<profile>/, the bindings from
# target/jvm/uniffi. It prints the Gradle properties that name them.
#
# The build shares the root target directory, so it reuses the workspace's compiled
# dependencies. JVM_PROFILE=dev builds the library without optimizations.
#
# Usage: scripts/jvm-native.sh [--print-properties]
set -euo pipefail

cd "$(dirname "$0")/.."

# Another build of the bindings deletes target/jvm/uniffi, so builds take turns.
# scripts/jvm-gradle.sh already holds the lock when it runs this script.
if [ -z "${SPARKLES_JVM_LOCKED:-}" ]; then
  SPARKLES_JVM_LOCKED=1 exec python3 scripts/with-lock.py .artifacts/jvm-native.lock \
    "$BASH" scripts/jvm-native.sh "$@"
fi

crate=crates/sparkles-ffi
profile="${JVM_PROFILE:-release}"
dir=debug
[ "$profile" = dev ] || dir="$profile"

# In development, compile the engine once for the library and the generator.
# Release libraries retain their own features and use an unoptimized generator.
features=()
if [ "$profile" = dev ]; then
  features+=(--features bindgen --bin uniffi-bindgen)
else
  mbx build --locked --manifest-path "$crate/Cargo.toml" --target-dir target \
    --features bindgen --bin uniffi-bindgen
fi
if [ "${SPARKLES_JVM_TEST_ALGORITHM_PROBE:-0}" = 1 ]; then
  features+=(--features algorithm-test-probe)
fi
mbx build --locked --manifest-path "$crate/Cargo.toml" --target-dir target \
  --profile "$profile" --lib "${features[@]}"

lib="target/$dir/libsparkles_ffi.so"
[ -e "$lib" ] || lib="target/$dir/libsparkles_ffi.dylib"
[ -e "$lib" ] || lib="target/$dir/sparkles_ffi.dll"

out=target/jvm/uniffi
rm -rf "$out"
target/debug/uniffi-bindgen generate --library "$lib" --language kotlin --no-format --metadata-no-deps \
  --config "$crate/bindgen.toml" --out-dir "$out" > /dev/null

if [ "${1:-}" = --print-properties ]; then
  echo "-Psparkles.nativeLib=$PWD/$lib -Psparkles.bindings=$PWD/$out"
fi

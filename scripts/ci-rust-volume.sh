#!/usr/bin/env bash
# Namespace attaches the profile's volume before checkout. Keep host tools
# separate from container binaries and targets separate between workflows.
set -euo pipefail

volume=${NSC_CACHE_PATH:-/cache}
if ! mountpoint -q "$volume"; then
  echo "::notice::No Namespace Cache Volume mounted at $volume. Building locally."
  exit 0
fi

scope=${1:?expected a build scope}
root=$volume/sparkles-$scope
if [[ $EUID == 0 ]]; then
  mkdir -p "$root"
else
  sudo install -d -o "$(id -u)" -g "$(id -g)" "$root"
fi
echo "SPARKLES_NVME=$root" >> "$GITHUB_ENV"
df -h "$volume"

# Docker sees bind mounts under the checkout at the same relative paths.
bind_cache() {
  mkdir -p "$root/$1" "$2"
  sudo mount --bind "$root/$1" "$2"
}

case "$scope" in
  server-gnu)
    # Boxington manages the target under MBX_CACHE_DIR inside manylinux.
    # No mount capability or sudo is required in the job container.
    ;;
  server-musl)
    # linux-release mounts a separate subtree directly into the builder.
    exit 0
    ;;
  node-musl)
    # Alpine mounts the checkout at /work and builds in /work/target.
    bind_cache target target
    exit 0
    ;;
  python-*)
    bind_cache wheel .cache
    # Maturin mounts the checkout and passes --target-dir target explicitly.
    bind_cache target target
    echo "RUSTUP_HOME=$root/rustup" >> "$GITHUB_ENV"
    exit 0
    ;;
  ci | jvm | node | client-server)
    bind_cache target target
    ;;
  desktop)
    # Format Wasm builds into target; Tauri builds into desktop/src-tauri/target.
    bind_cache target target
    bind_cache desktop-target desktop/src-tauri/target
    rm -rf desktop/src-tauri/target/release/bundle
    ;;
  *) exit 2 ;;
esac

mkdir -p "$root/cargo/bin" "$root/rustup" "$root/mbx"
{
  echo "CARGO_HOME=$root/cargo"
  echo "RUSTUP_HOME=$root/rustup"
  echo "MBX_CACHE_DIR=$root/mbx"
} >> "$GITHUB_ENV"
echo "$root/cargo/bin" >> "$GITHUB_PATH"

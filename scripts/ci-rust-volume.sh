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
  server-musl | node-musl)
    # linux-release mounts a separate subtree directly into the builder.
    exit 0
    ;;
  python-*)
    bind_cache wheel .cache
    echo "RUSTUP_HOME=$root/rustup" >> "$GITHUB_ENV"
    # Maturin sets CARGO_HOME and MBX_CACHE_DIR inside .cache and uses
    # Boxington's managed target there.
    exit 0
    ;;
  ci | jvm | node | client-server)
    bind_cache target target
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

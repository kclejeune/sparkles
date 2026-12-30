#!/usr/bin/env bash
# Namespace attaches the profile's volume before checkout. Keep host tools
# separate from container binaries and targets separate between workflows.
set -euo pipefail

volume=${NSC_CACHE_PATH:-/cache}
if [[ $volume != /* || $volume -ef / ]] || ! mountpoint -q "$volume"; then
  echo "::notice::No Namespace Cache Volume mounted at $volume. Building locally."
  exit 0
fi

# Serialize registration with cleanup. Jobs use the cache across several
# steps, long after the setup process has released this lock.
exec 9< "$volume"
if ! flock -w 120 9; then
  echo "::warning::Cannot lock $volume. Skipping Namespace cache operations."
  exit 0
fi

report_usage() {
  echo "Namespace Rust cache volume usage"
  du -shx -- "$volume" || echo "::warning::Incomplete usage summary for $volume"
  df -h "$volume"
}

# A directory's own mtime misses writes below it on pre-existing volumes.
# All current jobs also refresh the scope under the lock before using it.
# The seven-day window exceeds the longest of these jobs (three hours).
prune_inactive() {
  local dir parent recent
  for dir in "$volume"/sparkles-{jvm,node,node-musl,client-server,desktop,python-manylinux,python-musllinux,server-gnu,server-musl}; do
    [[ -d $dir && ! -L $dir ]] || continue
    recent=$(find "$dir" -xdev -newermt '7 days ago' -print -quit) || continue
    [[ -z $recent ]] || continue

    # Containers leave root-owned files. Remove only known disposable
    # directories. Boxington alone collects mbx, including in wheel and
    # image-specific release caches that may still hold target leases.
    echo "Pruning inactive Rust caches under $dir"
    for parent in "$dir"/release-* "$dir/wheel" "$dir"; do
      [[ -d $parent && ! -L $parent ]] || continue
      "${privileged[@]}" rm -rf --one-file-system -- \
        "$parent"/{target,desktop-target,cargo,rustup,container-rustup,pnpm} ||
        echo "::warning::Could not prune all Rust caches under $parent"
      "${privileged[@]}" rmdir --ignore-fail-on-non-empty -- "$parent" || true
    done
  done
}

# Keep the bind mount itself. Reclaim incremental data first so that a
# large incremental build need not evict reusable dependency artifacts.
over_limit() {
  local size
  [[ -d $1 && ! -L $1 ]] || return 1
  size=$(du -sx -BG -- "$1") || return 1
  echo "$size"
  ((${size%%G*} > $2))
}

finish_ci() {
  local cache remaining job=${SPARKLES_CI_VOLUME_JOB:?missing CI cache registration}
  [[ ${job%/*} == "$root" && ${job##*/} == .job.?????????? && -f $job && ! -L $job ]] || return 1
  rm -- "$job"
  # Expire registrations from cancelled jobs after a day.
  remaining=$(find "$root" -maxdepth 1 -type f -name '.job.??????????' \
    \( -mmin +1440 -delete -o -print \))
  if [[ -n $remaining ]]; then
    echo "Another CI job is using $root. Skipping cleanup."
    return
  fi
  if over_limit "$root/target" 24; then
    if [[ ! -L $root/target/debug ]]; then
      rm -rf --one-file-system -- "$root/target/debug/incremental"
    fi
    if over_limit "$root/target" 24; then
      echo "Clearing plain Cargo target above 24 GiB"
      find "$root/target" -mindepth 1 -maxdepth 1 -exec rm -rf --one-file-system -- {} +
    fi
  fi
  if [[ ! -L $root/cargo ]]; then
    for cache in "$root/cargo"/{registry,git}; do
      if over_limit "$cache" 4; then
        echo "Clearing $cache above 4 GiB"
        rm -rf --one-file-system -- "$cache"
      fi
    done
  fi
}

scope=${1:?expected a build scope}
case "$scope" in
  ci-cleanup) root=$volume/sparkles-ci ;;
  ci | jvm | node | node-musl | client-server | desktop | python-manylinux | python-musllinux | server-gnu | server-musl)
    root=$volume/sparkles-$scope
    ;;
  *) exit 2 ;;
esac
if [[ -L $root ]]; then
  echo "::warning::Skipping symlinked cache $root"
  exit 0
fi
if [[ $scope == ci-cleanup ]]; then
  finish_ci
  exec 9<&-
  report_usage
  exit 0
fi

privileged=()
if [[ $EUID == 0 ]]; then
  mkdir -p "$root"
else
  privileged=(sudo)
  sudo install -d -o "$(id -u)" -g "$(id -g)" "$root"
fi
touch "$root"
if [[ $scope == ci ]]; then
  job=$(mktemp "$root/.job.XXXXXXXXXX")
  echo "SPARKLES_CI_VOLUME_JOB=$job" >> "$GITHUB_ENV"
  prune_inactive
fi
echo "SPARKLES_NVME=$root" >> "$GITHUB_ENV"
exec 9<&-
report_usage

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

#!/usr/bin/env bash
# Namespace attaches the profile's volume before checkout. Keep host tools
# separate from container binaries and targets separate between workflows.
set -euo pipefail

volume=${NSC_CACHE_PATH:-/cache}
# Only the simulated mount harness supplies an alternate expected path.
# Require the literal canonical path even in tests, including every ancestor.
if [[ $volume != "${SPARKLES_CI_TEST_VOLUME:-/cache}" || $volume != /* || $volume -ef / ||
  ! -d $volume || -L $volume || $(realpath -e -- "$volume") != "$volume" ]] || ! mountpoint -q "$volume"; then
  echo "::notice::No Namespace Cache Volume mounted at $volume. Building locally."
  exit 0
fi

# Older revisions use sparkles-<scope> without registering. Start cold in
# a separate generation for every scope. Neither CI trimming nor idle pruning
# migrates or removes legacy data, even if an old job only reads warm files.
prefix=$volume/sparkles-v2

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

# Check descendants as well as the scope mtime. All jobs in this generation
# refresh their scope under the lock before using it.
# The seven-day window exceeds the longest of these jobs (three hours).
prune_inactive() {
  local dir parent recent used
  for dir in "$prefix"-{jvm,node,node-musl,client-server,desktop,python-manylinux,python-musllinux,sdist,server-gnu,server-musl}; do
    [[ -d $dir && ! -L $dir ]] || continue
    recent=$(find "$dir" -xdev -newermt '7 days ago' -print -quit) || continue
    [[ -z $recent ]] || continue
    used=$(stat -c %Y -- "$dir")

    # Containers leave root-owned files. Remove only known disposable
    # directories and keep mbx, including in wheel and image-specific release
    # caches. ci-volume-budget.sh removes whole caches when the volume fills up.
    echo "Pruning inactive Rust caches under $dir"
    for parent in "$dir"/release-* "$dir/wheel" "$dir"; do
      [[ -d $parent && ! -L $parent ]] || continue
      "${privileged[@]}" rm -rf --one-file-system -- \
        "$parent"/{target,desktop-target,cargo,rustup,container-rustup,pnpm} ||
        echo "::warning::Could not prune all Rust caches under $parent"
      "${privileged[@]}" rmdir --ignore-fail-on-non-empty -- "$parent" || true
    done
    # The budget orders the builds by this time.
    [[ ! -d $dir ]] || "${privileged[@]}" touch -d "@$used" -- "$dir"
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
  ci-cleanup) root=$prefix-ci ;;
  ci | jvm | node | node-musl | client-server | desktop | python-manylinux | python-musllinux | sdist | server-gnu | server-musl)
    root=$prefix-$scope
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

# Reject aliases before registering or mounting any part of a multi-mount
# job. Another scope's cleanup cannot see this job's registration.
for path in "$root"/{target,desktop-target,wheel,wheel/cargo,wheel/container-rustup,wheel/mbx,cargo,rustup,mbx,nextest}; do
  if [[ -L $path ]]; then
    echo "::warning::Skipping symlinked cache $path"
    exit 0
  fi
done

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
limits=$("${BASH_SOURCE[0]%/*}/ci-volume-budget.sh" limits "$root")
# Boxington also collects during a build. Replace the workflow's limits, which size
# the stores for GitHub's cache.
{
  echo "SPARKLES_NVME=$root"
  echo "$limits"
} >> "$GITHUB_ENV"
exec 9<&-
report_usage

# Docker sees bind mounts under the checkout at the same relative paths.
bind_cache() {
  local source=$root/$1
  mkdir -p "$source" "$2"
  # Every source must still resolve to its own path under the canonical volume.
  if [[ -L $source || $(realpath -e -- "$source") != "$source" ]]; then
    echo "::error::Refusing redirected cache bind source $source"
    exit 1
  fi
  sudo mount --bind "$source" "$2"
}

clear_desktop_bundles() {
  local source_root=$root/desktop-target
  local target=desktop/src-tauri/target
  local target_real release bundle path

  # Validate the volume-side desktop-target children before touching the mounted view.
  if [[ -L $source_root || ! -d $source_root || $(realpath -e -- "$source_root") != "$source_root" ]]; then
    echo "::error::Refusing redirected cache bind source $source_root"
    exit 1
  fi
  for path in "$source_root/release" "$source_root/release/bundle"; do
    if [[ -L $path ]] || { [[ -e $path ]] && [[ $(realpath -e -- "$path") != "$path" ]]; }; then
      echo "::error::Refusing redirected desktop bundle path $path"
      exit 1
    fi
  done

  if [[ -L desktop || -L desktop/src-tauri || -L $target ]]; then
    echo "::error::Refusing symlinked desktop target path under $target"
    exit 1
  fi
  target_real=$(realpath -e -- "$target")
  if [[ $target_real != "$(realpath -e -- .)/$target" ]]; then
    echo "::error::Refusing redirected desktop target path $target"
    exit 1
  fi
  release=$target/release
  bundle=$release/bundle
  for path in "$release" "$bundle"; do
    if [[ -L $path ]] || { [[ -e $path ]] && [[ $(realpath -e -- "$path") != "$target_real/${path#"$target"/}" ]]; }; then
      echo "::error::Refusing redirected desktop bundle path $path"
      exit 1
    fi
  done
  [[ -e $bundle ]] || return 0
  rm -rf --one-file-system -- "$bundle"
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
    # Maturin mounts the checkout and passes --target-dir target explicitly. The
    # workflow mounts the volume in the container for the other directories.
    bind_cache target target
    mkdir -p "$root/wheel"/{cargo,container-rustup,mbx}
    {
      echo "CARGO_HOME=$root/wheel/cargo"
      echo "RUSTUP_HOME=$root/rustup"
      echo "MBX_CACHE_DIR=$root/wheel/mbx"
    } >> "$GITHUB_ENV"
    exit 0
    ;;
  ci | jvm | node | client-server | sdist)
    bind_cache target target
    ;;
  desktop)
    # Format Wasm builds into target; Tauri builds into desktop/src-tauri/target.
    bind_cache target target
    bind_cache desktop-target desktop/src-tauri/target
    clear_desktop_bundles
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

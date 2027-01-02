#!/usr/bin/env bash
# Keep a Namespace Cache Volume below its configured size. Namespace still saves a
# larger volume, but starts the next job from an empty one. Boxington limits one
# store at a time, so this script counts everything on the volume, removes the
# caches of the builds that ran longest ago and gives the current store the rest.
#
#   limits ROOT [RELEASE]  print the store's limits for GITHUB_ENV or GITHUB_OUTPUT
#   collect                collect MBX_CACHE_DIR after a build on SPARKLES_NVME
#   trim ROOT RELEASE      remove old caches after a container build, then collect RELEASE
#
# Each job works on a private copy of the volume, so no other job can be using the
# caches that this removes. Runs on macOS's bash 3.2.
set -euo pipefail

# Sizes are in KiB, as du reports them.
gib=$((1024 * 1024))
# One store never needs more than 40 GiB, and a build with less than 16 GiB loses
# much of its cache.
store_most=$((40 * gib))
store_least=$((16 * gib))
# A first build adds about this much outside its store.
plain_first=$((12 * gib))

mode=${1:?expected limits, collect or trim}
release=
case "$mode" in
  limits)
    root=${2:?expected a cache directory}
    release=${3:-}
    ;;
  collect) root=${SPARKLES_NVME:?expected a cache volume} ;;
  trim)
    root=${2:?expected a cache directory}
    release=${3:?expected a release cache}
    ;;
  *) exit 2 ;;
esac
volume=${root%/*}
case "${root##*/}" in
  sparkles-v2-*) family=$volume/sparkles-v2- ;;
  sparkles-macos-v1-*) family=$volume/sparkles-macos-v1- ;;
  *) family= ;;
esac
if [[ $root != /* || -z $volume || -z $family || ! -d $root || -L $root ]]; then
  echo "::error::Refusing cache directory $root" >&2
  exit 1
fi
if [[ -n $release && (${release%/*} != "$root" || ${release##*/} != release-* || ! -d $release || -L $release) ]]; then
  echo "::error::Refusing release cache $release" >&2
  exit 1
fi

# Containers leave files that only root can read or remove.
as_root() {
  if [[ $EUID == 0 ]]; then "$@"; else sudo "$@"; fi
}

usage() {
  local size
  size=$(as_root du -skx -- "$1") || echo "::warning::Incomplete usage summary for $1" >&2
  size=${size%%[!0-9]*}
  echo "${size:-0}"
}

# Namespace does not document what df shows for a volume. Use the sizes that
# docs/DEVELOPMENT.md gives for the profiles, or the file system's if it is smaller.
if [[ -n ${CI_VOLUME_CAPACITY_BYTES:-} ]]; then
  if [[ ! $CI_VOLUME_CAPACITY_BYTES =~ ^[1-9][0-9]{0,17}$ ]]; then
    echo "::error::CI_VOLUME_CAPACITY_BYTES must be a number of bytes" >&2
    exit 2
  fi
  capacity=$((CI_VOLUME_CAPACITY_BYTES / 1024))
else
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) capacity=$((100000000000 / 1024)) ;;
    *) capacity=$((60000000000 / 1024)) ;;
  esac
  # The size is three columns before the percentage.
  disk=$(df -Pk -- "$volume" | awk 'NR == 2 { for (i = 4; i <= NF; i++) if ($i ~ /^[0-9]+%$/) { print $(i - 3); exit } }')
  if [[ $disk =~ ^[0-9]+$ ]] && ((disk < capacity)); then capacity=$disk; fi
fi
# The rest is room for builds that add more than expected.
limit=$((capacity * 4 / 5))

# Every store that the current step can still use. An empty name matches nothing,
# because bash 3.2 rejects an empty array under set -u.
stores=("")
stores_usage() {
  local store size total=0
  for store in "${stores[@]}"; do
    [[ -n $store && -d $store && ! -L $store ]] || continue
    size=$(usage "$store")
    total=$((total + size))
  done
  echo "$total"
}

# Each job touches its directory, so the modification time orders the builds. Sets
# victim, because a command substitution would drop newlines at the end of a name.
victim=
find_oldest() {
  local path
  victim=
  for path in "$@"; do
    [[ -d $path && ! -L $path && $path != "$root" && $path != "$release" ]] || continue
    if [[ -z $victim || $path -ot $victim ]]; then victim=$path; fi
  done
}

remove() {
  local boundary=--one-file-system
  if [[ $1 == "$root" || $1 == "$release" ]]; then
    echo "::error::Refusing to remove the active cache $1" >&2
    return 1
  fi
  if [[ $(uname -s) == Darwin ]]; then boundary=-x; fi
  echo "Removing $1 to keep the cache volume below its size" >&2
  as_root rm -rf "$boundary" -- "$1" || true
  if [[ -e $1 || -L $1 ]]; then
    echo "::warning::Could not remove $1" >&2
    return 1
  fi
}

# Set others to the usage outside the stores.
others=0
measure_others() {
  local stored
  others=$(usage "$volume")
  stored=$(stores_usage)
  others=$((others - stored))
}

# Remove old caches until the stores can use NEED. Fails when no cache is left to remove.
growth=0
make_room() {
  local need=$1
  while :; do
    measure_others
    if ((others + need <= limit)); then return 0; fi
    victim=
    # A release cache has the builder's digest in its name. Another one in the same
    # directory belongs to an earlier toolchain or image.
    if [[ -n $release ]]; then find_oldest "$root"/release-*; fi
    if [[ -z $victim ]]; then find_oldest "$family"*; fi
    if [[ -z $victim ]]; then return 1; fi
    remove "$victim" || return 1
  done
}

# Keep room for the targets, toolchains and downloads that the build has yet to add.
# A container collects its store before the host can count them.
expect_growth() {
  local all stored
  all=$(usage "$root")
  stores=("$root/mbx" "$root/wheel/mbx" "$root"/release-*/mbx)
  stored=$(stores_usage)
  growth=$((plain_first - all + stored))
  if ((growth < 0)); then growth=0; fi
  if [[ -n $release ]]; then stores=("$release/mbx"); fi
}

# Before a build, its own targets, toolchains and downloads can go too.
clear_plain_caches() {
  local path
  for path in "$root"/* "$root"/wheel/* "$root"/release-*/*; do
    case "${path##*/}" in mbx | wheel | release-*) continue ;; esac
    [[ ! -L ${path%/*} ]] || continue
    if [[ -e $path || -L $path ]]; then remove "$path" || true; fi
  done
}

print_limits() {
  local total=$((limit - others - growth))
  if ((total > store_most)); then total=$store_most; fi
  total=$((total / gib))
  if ((total < 1)); then
    echo "::warning::Other files fill the cache volume $volume" >&2
    total=1
  fi
  # Leave an eighth for managed targets and incremental state.
  local objects=$((total * 7 / 8))
  if ((objects < 1)); then objects=1; fi
  echo "MBX_GC_MAX_SIZE=${objects}GiB"
  echo "MBX_GC_MAX_TOTAL_SIZE=${total}GiB"
}

export_limits() {
  local limits line
  limits=$(print_limits)
  while IFS= read -r line; do export "${line?}"; done <<< "$limits"
  echo "$limits"
}

# The container collected to limits from before the build, and its targets and downloads
# grew since. Its jobs may have no Boxington on the host, so use the one that the
# container installed in its cache. The container's root user owns the store.
collect_release() {
  local mbx=$release/boxington/bin/mbx
  [[ -d $release/mbx && ! -L $release/mbx ]] || return 0
  stores=("$release/mbx")
  measure_others
  export_limits
  if [[ ! -x $mbx ]]; then mbx=$(command -v mbx) || mbx=mbx; fi
  as_root env MBX_CACHE_DIR="$release/mbx" MBX_GC_MAX_SIZE="$MBX_GC_MAX_SIZE" \
    MBX_GC_MAX_TOTAL_SIZE="$MBX_GC_MAX_TOTAL_SIZE" "$mbx" gc ||
    echo "::warning::Could not collect $release/mbx" >&2
}

check_total() {
  stores=("")
  make_room 0 || echo "::warning::$volume is above $((limit / gib)) GiB. Namespace may discard it." >&2
}

case "$mode" in
  limits)
    expect_growth
    if ! make_room $((store_least + growth)) && [[ -z $release ]]; then
      clear_plain_caches
      expect_growth
      make_room $((store_least + growth)) || true
    fi
    print_limits
    ;;
  collect)
    # Targets and downloads grew during the build, so the earlier limits may be too high.
    stores=("${MBX_CACHE_DIR:?expected a Boxington store}")
    need=$(stores_usage)
    if ((need > store_least)); then need=$store_least; fi
    make_room "$need" || true
    export_limits
    mbx gc
    check_total
    ;;
  trim)
    make_room 0 || collect_release
    check_total
    ;;
esac

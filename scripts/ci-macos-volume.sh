#!/usr/bin/env bash
# Prepare a Namespace macOS runner for a release build: use the pinned Rust
# toolchain and put the caches on the cache volume. Without a mounted volume the
# job keeps its default directories. macOS has no bind mounts, flock or
# GNU coreutils, so this does not share ci-rust-volume.sh. Each job works on a
# private copy of the volume, and needs no lock. Runs on macOS's bash 3.2.
set -euo pipefail

scope=${1:?expected a build scope}
case "$scope" in
  server | desktop | python | node | jvm) ;;
  *) exit 2 ;;
esac

# The image also carries Homebrew's Rust, which ignores rust-toolchain.toml. Put
# rustup's commands ahead of it. rustup picks the command from the name it runs as.
if rustup=$(command -v rustup); then
  commands=$RUNNER_TEMP/rustup-commands
  mkdir -p "$commands"
  for tool in cargo rustc rustdoc; do
    ln -sf "$rustup" "$commands/$tool"
  done
  echo "$commands" >> "$GITHUB_PATH"
fi

# Namespace exports the mount path. Its API documents /Volumes/cache for macOS.
requested=${NSC_CACHE_PATH:-/Volumes/cache}
volume=
if [[ $requested == /* && -d $requested ]]; then
  volume=$(cd -- "$requested" && pwd -P)
fi
# A plain directory on the system disk is discarded with the runner. df names the
# mount after the capacity column, and the name can contain spaces.
if [[ -z $volume || $volume == / ||
  $(df -P -- "$volume" | sed -n '2s/^.*[0-9]% *//p') != "$volume" ]]; then
  echo "::notice::No Namespace Cache Volume mounted at $requested. Building locally."
  exit 0
fi

root=$volume/sparkles-macos-v1-$scope
for path in "$root" "$root"/{cargo,cargo/bin,rustup,mbx,pnpm,gradle,pip,uv}; do
  if [[ -L $path ]]; then
    echo "::warning::Skipping symlinked cache $path"
    exit 0
  fi
done
sudo install -d -o "$(id -u)" -g "$(id -g)" "$root"
# The budget script removes the caches of the builds that ran longest ago.
touch "$root"
limits=$("${BASH_SOURCE[0]%/*}/ci-volume-budget.sh" limits "$root")
mkdir -p "$root"/{cargo/bin,rustup,mbx,pnpm,gradle,pip,uv}

echo "Namespace macOS cache volume usage"
du -shx "$volume" || echo "::warning::Incomplete usage summary for $volume"
df -h "$volume"

# Boxington also collects during a build. Replace the workflow's limits, which size
# the stores for GitHub's cache.
{
  echo "SPARKLES_NVME=$root"
  echo "$limits"
  echo "CARGO_HOME=$root/cargo"
  echo "RUSTUP_HOME=$root/rustup"
  echo "MBX_CACHE_DIR=$root/mbx"
  # pnpm takes its store from this setting and ignores PNPM_STORE_DIR.
  echo "npm_config_store_dir=$root/pnpm"
  echo "GRADLE_USER_HOME=$root/gradle"
  echo "PIP_CACHE_DIR=$root/pip"
  echo "UV_CACHE_DIR=$root/uv"
} >> "$GITHUB_ENV"
echo "$root/cargo/bin" >> "$GITHUB_PATH"

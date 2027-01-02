#!/usr/bin/env bash
# Build with native compilers on the matching architecture. The container
# gets a read-only checkout, a managed target and one output directory.
set -euo pipefail
cd "$(dirname "$0")/.."
kind=${1:?expected server, jvm or node}
abi=${2:?expected gnu or musl}
arch=$(uname -m)
target=$arch-unknown-linux-$abi
# Server ThinLTO needs the container's full memory allowance on hosted runners.
case $kind in
  server) jobs=1 ;;
  jvm) jobs=2 ;;
  node)
    # Only the GNU addon uses this builder. Alpine runs ci-node-musl.sh.
    [ "$abi" = gnu ] || exit 2
    jobs=2
    ;;
  *) exit 2 ;;
esac
case $target in
  x86_64-unknown-linux-gnu)
    image=$(python3 -c 'import json; print(json.load(open("scripts/server-artifact-images.json"))["builder"])')
    runtime=docker.io/library/rockylinux@sha256:d4eb7e54a7d6ca9b6409975c94fea6f03b351f9da7806808601f548b2a881d5b
    ;;
  aarch64-unknown-linux-gnu)
    image=quay.io/pypa/manylinux_2_28_aarch64@sha256:1f465d74b21124b939ef162897c89b92d97d287e3e82480618edd5a9ae5126a6
    runtime=docker.io/library/rockylinux@sha256:4b688b12e955d25067b5c6830420e7cf62fb103b05df6fda48fa1b44d671655a
    ;;
  x86_64-unknown-linux-musl | aarch64-unknown-linux-musl)
    image=alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f
    runtime=$image
    ;;
  *) exit 2 ;;
esac
if [ "${3:-}" = --image ]; then
  echo "$image"
  exit 0
fi

# Validate every existing path component between base and path before creating missing directories.
ensure_confined_dir() {
  local base=$1 path=$2 label=$3 rel cur part
  if [[ $base != /* || ! -d $base || -L $base || $(realpath -e -- "$base") != "$base" ]]; then
    echo "::error::Refusing redirected cache volume $base" >&2
    exit 1
  fi
  if [[ $path != "$base" && $path != "$base/"* ]]; then
    echo "::error::Refusing $label outside $base: $path" >&2
    exit 1
  fi
  if [[ $path != "$base" ]]; then
    rel=${path#"$base"/}
    if [[ -z $rel || $rel == */ || /$rel/ == *//* || /$rel/ == */./* || /$rel/ == */../* ]]; then
      echo "::error::Refusing non-canonical $label $path" >&2
      exit 1
    fi
    cur=$base
    while [[ -n $rel ]]; do
      part=${rel%%/*}
      if [[ $rel == */* ]]; then
        rel=${rel#*/}
      else
        rel=
      fi
      cur=$cur/$part
      if [[ -L $cur ]]; then
        echo "::error::Refusing symlinked $label $cur" >&2
        exit 1
      fi
      if [[ -e $cur && ! -d $cur ]]; then
        echo "::error::Refusing non-directory $label $cur" >&2
        exit 1
      fi
    done
  fi
  mkdir -p -- "$path"
  if [[ -L $path || ! -d $path || $(realpath -e -- "$path") != "$path" ]]; then
    echo "::error::Refusing redirected $label $path" >&2
    exit 1
  fi
}

memory=(--memory 13g --memory-swap 15g)
cache=()
if [ -n "${SPARKLES_RELEASE_CACHE:-}" ]; then
  if [[ -n ${SPARKLES_NVME:-} ]]; then
    ensure_confined_dir "$SPARKLES_NVME" "$SPARKLES_RELEASE_CACHE" "release cache"
  elif [[ -L $SPARKLES_RELEASE_CACHE ]]; then
    echo "::error::Refusing symlinked release cache $SPARKLES_RELEASE_CACHE" >&2
    exit 1
  fi
  # Only the builder sees the cache. The smoke test gets just the binary.
  cache=(-v "$SPARKLES_RELEASE_CACHE:/cache" -e CARGO_HOME=/cache/cargo)
  if [[ -n ${SPARKLES_NVME:-} ]]; then
    memory=(--memory 30g --memory-swap 34g)
    jobs=$(nproc)
    # ci-volume-budget.sh sets the limits from the free part of the volume.
    cache+=(-e MBX_GC_MAX_SIZE="${MBX_GC_MAX_SIZE:?}" -e MBX_GC_MAX_TOTAL_SIZE="${MBX_GC_MAX_TOTAL_SIZE:?}")
    cache+=(-e RUSTUP_HOME=/cache/rustup -e MBX_CACHE_DIR=/cache/mbx -e MBX_CACHE_LINKS=0)
    # The host runs this Boxington when the store has to shrink after the build.
    cache+=(-e MBX_INSTALL_DIR=/cache/boxington)
    # Binding builds pass --target-dir target in the unpacked source tree.
    # Only the server uses Boxington's managed target under /cache/mbx.
    if [[ $kind != server ]]; then
      ensure_confined_dir "$SPARKLES_NVME" "$SPARKLES_RELEASE_CACHE/target" "cache bind source"
      cache+=(-v "$SPARKLES_RELEASE_CACHE/target:/build/target")
    fi
  elif [[ $kind == server && $target == aarch64-unknown-linux-musl ]]; then
    # Keep the native ThinLTO memory budget. Only the object store and crate
    # downloads survive the job, never the managed target or incremental state.
    cache+=(-e MBX_CACHE_DIR=/cache/mbx -e MBX_CACHE_LINKS=0 -e MBX_GC_MAX_SIZE=2GiB)
  elif [ "$kind" != server ]; then
    cache+=(-e MBX_CACHE_DIR=/cache/mbx -e MBX_CACHE_LINKS=0)
  fi
fi
out=$PWD/.artifacts/$kind-$target
mkdir -p .artifacts
mkdir "$out"
docker run --rm -i "${memory[@]}" --pids-limit 2048 \
  "${cache[@]}" -v "$PWD:/src:ro" -v "$out:/out" -w /build -e kind="$kind" -e abi="$abi" -e target="$target" -e JVM_PROFILE \
  -e builder="$image" -e CARGO_BUILD_JOBS="$jobs" -e CARGO_INCREMENTAL=0 \
  "$image" sh -ec '
    if [ "$abi" = musl ]; then
      apk add --no-cache bash build-base cmake perl curl git linux-headers python3
    fi
    exec bash -s
  ' << 'BUILD'
set -euo pipefail
# The archive excludes cached runner targets and mutable compiler state.
# Discard commit timestamps so a persisted /build/target never skips rebuilds.
git -c safe.directory=/src -C /src archive HEAD | tar -xm
# The archive has no Git metadata, so the build scripts take the commit from here.
SPARKLES_BUILD_COMMIT=$(git -c safe.directory=/src -C /src rev-parse --verify HEAD)
export SPARKLES_BUILD_COMMIT
export PATH=/opt/python/cp313-cp313/bin:${CARGO_HOME:-$HOME/.cargo}/bin:$PWD/scripts:$PATH
if ! command -v rustup > /dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path --default-toolchain none
fi
# shellcheck source=scripts/install-mbx-container.sh
source scripts/install-mbx-container.sh
export MBX_TARGET_VIEWS=1
case $kind in
  server)
    test -s /src/ui/build/index.html
    cp -r /src/ui/build ui/build
    # Match the x86_64 GNU candidate and keep the server's ELF line tables.
    export CARGO_PROFILE_RELEASE_DEBUG=0
    mbx sparkles-task -- bash -ec '
      mbx build --locked --release --config profile.release.package.sparkles-server.debug=1 \
        -p sparkles-server --bin sparkles --target "$target"
      git config --global --add safe.directory /src
      python3 scripts/server-artifact.py pack --target "$target" --source /src \
        --binary "target/$target/release/sparkles" --builder "$builder" --out /out/dist
      cp "target/$target/release/sparkles" /out/
    '
    ;;
  node)
    mbx sparkles-task -- bash -ec '
      mbx build --locked --release --manifest-path crates/sparkles-node/Cargo.toml --target-dir target
      cp target/release/libsparkles_node.so /out/
    '
    ;;
  jvm)
    scripts/jvm-native.sh
    if [ "$JVM_PROFILE" = dev ]; then
      cp target/debug/libsparkles_ffi.so /out/
    else
      # UniFFI reads the ELF symbol table. Keep its globals so the packaged
      # library can still regenerate the Kotlin bindings.
      strip -x -o /out/libsparkles_ffi.so target/release/libsparkles_ffi.so
    fi
    cp -r target/jvm/uniffi /out/
    ;;
  *) exit 2 ;;
esac
if [ "${MBX_CACHE_DIR:-}" = /cache/mbx ]; then
  mbx gc --max-size "${MBX_GC_MAX_SIZE:-512MiB}"
fi
BUILD
if [ "$kind" = node ]; then
  python3 scripts/server-artifact.py audit --arch "$arch" --kind node --binary "$out/libsparkles_node.so"
  cpu=x64
  [ "$arch" != aarch64 ] || cpu=arm64
  mkdir -p js/engine/native
  cp "$out/libsparkles_node.so" "js/engine/native/sparkles.linux-$cpu-gnu.node"
elif [ "$kind" = jvm ]; then
  dir=release
  [ "$JVM_PROFILE" != dev ] || dir=debug
  python3 scripts/server-artifact.py audit --arch "$arch" --kind jvm --binary "$out/libsparkles_ffi.so"
  mkdir -p "target/$dir" target/jvm
  cp "$out/libsparkles_ffi.so" "target/$dir/"
  rm -rf target/jvm/uniffi
  cp -r "$out/uniffi" target/jvm/
else
  python3 scripts/server-artifact.py audit --arch "$arch" --kind "$abi" --binary "$out/sparkles"
  docker run --rm -v "$out:/candidate:ro" "$runtime" /candidate/sparkles --version
fi

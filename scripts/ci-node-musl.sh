#!/usr/bin/env bash
# Run inside the Alpine Node build container after its Bash bootstrap.
set -euo pipefail
apk add --no-cache curl build-base cmake perl git
export CARGO_HOME=/cache/cargo RUSTUP_HOME=/cache/rustup
export PATH="$CARGO_HOME/bin:$PATH"
if [ ! -x "$CARGO_HOME/bin/cargo" ]; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path --default-toolchain none
fi
# shellcheck source=scripts/install-mbx-container.sh
source scripts/install-mbx-container.sh
npm install -g pnpm@10.34.5
pnpm config set store-dir /cache/pnpm
pnpm --dir js install --frozen-lockfile
# Another user owns the mounted checkout, so Git refuses it in the build scripts.
SPARKLES_BUILD_COMMIT=$(git -c safe.directory=/work rev-parse --verify HEAD)
export SPARKLES_BUILD_COMMIT
bash scripts/node-native.sh
mbx gc --max-size "${MBX_GC_MAX_SIZE:-512MiB}"
pnpm --dir js build
node --test js/common/test/*.test.mjs js/client/test/*.test.mjs js/engine/test/*.test.mjs
node js/scripts/platforms.mjs
node js/scripts/pack-runtime.mjs packed
mkdir installed
cd installed
npm init -y
npm install --offline --ignore-scripts --omit=optional ../packed/*.tgz
cp ../js/scripts/packed-smoke.mjs ../js/scripts/packed-types.mts .
node packed-smoke.mjs
node node_modules/typescript/bin/tsc --noEmit --strict --target es2023 --module nodenext packed-types.mts

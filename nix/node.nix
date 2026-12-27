# Native Node-API addon, distributable TypeScript packages and installed-package smoke.
#
# The native addon is built in two Crane layers from crates/sparkles-node/Cargo.lock
# (`nativeDeps` for third-party crates, then `native` for the binding's transitive
# `binding-deps` workspace closure) with its own fileset separate from `js/`, so edits to
# TypeScript sources or unrelated crates never rebuild the Rust addon.
{
  lib,
  craneLib,
  nodejs_24,
  pnpm_10,
  fetchPnpmDeps,
  pnpmConfigHook,
  stdenvNoCC,
  runCommand,
}:
let
  version = (lib.importTOML ../crates/sparkles-node/Cargo.toml).package.version;
  sources = import ./sources.nix { inherit lib craneLib; };

  nativeCommonArgs = {
    pname = "sparkles-node-native";
    inherit version;
    strictDeps = true;
    sourceRoot = "source/crates/sparkles-node";
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../crates/sparkles-node/Cargo.lock; };
  };

  nativeDeps = craneLib.buildDepsOnly (
    nativeCommonArgs
    // {
      dummySrc = sources.mkBindingDummySrc {
        bindingCrate = "sparkles-node";
        cargoLock = ../crates/sparkles-node/Cargo.lock;
      };
      buildPhaseCargoCommand = "cargoWithProfile build --locked";
      doCheck = false;
    }
  );

  nativeSrc = sources.mkBindingSrc {
    bindingCrate = "sparkles-node";
    cargoLock = ../crates/sparkles-node/Cargo.lock;
  };

  native = craneLib.buildPackage (
    nativeCommonArgs
    // {
      src = nativeSrc;
      postPatch = sources.bindingExampleStubs nativeDeps.src;
      cargoArtifacts = nativeDeps;
      cargoExtraArgs = "--locked";
      doCheck = false;
      passthru = {
        cargoArtifacts = nativeDeps;
      };
      meta = {
        description = "Sparkles Node-API addon";
        license = lib.licenses.asl20;
        platforms = lib.platforms.unix;
      };
    }
  );

  jsSrc = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.difference ../js (
      lib.fileset.unions [
        ../js/common/test
        ../js/client/test
        ../js/engine/test
        (lib.fileset.difference ../js/scripts (
          lib.fileset.unions [
            ../js/scripts/pack-runtime.mjs
            ../js/scripts/platforms.mjs
          ]
        ))
        (lib.fileset.maybeMissing ../js/node_modules)
        (lib.fileset.maybeMissing ../js/engine/native)
        (lib.fileset.fileFilter (file: file.hasExt "node") ../js/engine/npm)
        (lib.fileset.maybeMissing ../js/common/dist)
        (lib.fileset.maybeMissing ../js/client/dist)
        (lib.fileset.maybeMissing ../js/engine/dist)
      ]
    );
  };

  packages = stdenvNoCC.mkDerivation (final: {
    pname = "sparkles-js-packages";
    inherit version;
    src = jsSrc;
    nativeBuildInputs = [
      nodejs_24
      pnpm_10
      pnpmConfigHook
    ];
    pnpmRoot = "js";
    pnpmDeps = fetchPnpmDeps {
      src = jsSrc;
      sourceRoot = "${jsSrc.name}/js";
      pname = final.pname;
      inherit version;
      pnpm = pnpm_10;
      fetcherVersion = 4;
      hash = "sha256-yNsd6zJJ092HKi6MlQuLhOdrNzKOqu0nGYq07+f1Q8I=";
    };
    buildPhase = ''
      cd js
      pnpm build
      mkdir -p engine/native
      case "${nodejs_24.system}" in *darwin) platform=darwin; library=libsparkles_node.dylib ;; *) platform=linux; library=libsparkles_node.so ;; esac
      arch=$(node -p process.arch)
      suffix=
      if [ "$platform" = linux ]; then suffix=-gnu; fi
      cp ${native}/lib/$library engine/native/sparkles.$platform-$arch$suffix.node
      node scripts/platforms.mjs
    '';
    installPhase = ''
      mkdir -p $out
      export npm_config_cache=$TMPDIR/npm-cache
      node scripts/pack-runtime.mjs $out
    '';
    meta = {
      description = "Sparkles JavaScript package archives";
      license = lib.licenses.asl20;
      platforms = lib.platforms.unix;
    };
  });
  check = runCommand "sparkles-node-installed-check" { nativeBuildInputs = [ nodejs_24 ]; } ''
    export npm_config_cache=$TMPDIR/npm-cache
    mkdir project
    cd project
    npm init -y >/dev/null
    npm install --offline --ignore-scripts --omit=optional ${packages}/*.tgz >/dev/null
    cp ${../js/scripts/packed-smoke.mjs} packed-smoke.mjs
    cp ${../js/scripts/packed-types.mts} packed-types.mts
    node packed-smoke.mjs
    node node_modules/typescript/bin/tsc --noEmit --strict --target es2023 --module nodenext packed-types.mts
    touch $out
  '';
in
{
  inherit native packages check;
}

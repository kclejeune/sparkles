# The `sparkles` binary: Jena-style CLI (load, query, update, dump, compact, backup,
# stats, infer, shacl) and the Fuseki-compatible server (`sparkles serve`).
# With `ui = null` the web UI is not built (no Node.js) and /ui shows a placeholder.
#
# The build is layered in four Crane derivations using incremental zstd artifacts
# (`target.tar.zst` + `.prev` chains on Linux):
#   0. `deps3p` (`sparkles-3p-deps`) builds registry dependencies with the real
#      oxrdfxml patch. Workspace crates and spargebra stay stubbed.
#   1. `depsFoundation` (`sparkles-deps-foundation`): builds on `deps3p` and compiles
#      the vendored crates plus all upstream and independent workspace crates that do not
#      depend on `sparkles-core` (`sparkles-ontology`, `sparkles-owl`, `sparkles-geometry`,
#      `sparkles-text`, `sparkles-graph`, `sparkles-fmt`, `sparkles-embed`,
#      `sparkles-office`, `sparkles-openapi`, `sparkles-lsp`, etc.). Editing
#      `sparkles-core`, satellites, `sparkles`, or the server crates hits Layers 0 and 1
#      in the cache.
#   2. `depsEngine` (`sparkles-deps-engine`): builds on `depsFoundation` and compiles
#      `sparkles-core`, its satellites (`mapping`, `schema`, `incremental`, `reasoner`,
#      `shacl`, `shex`, `graphql`, `cypher`, `backup`), and the `sparkles` facade, keeping
#      `sparkles-runtime`, `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, and `sparkles-server`
#      stubbed. Editing the server crates hits Layers 0, 1, and 2 in the cache.
#   3. `sparkles-cli` (`bin`): builds on `depsEngine`, compiling `sparkles-runtime`,
#      `sparkles-http`, `sparkles-mcp`, `sparkles-assist`, and `sparkles-server`, and linking the final binary.
#
# The unit tests (`passthru.tests`, the flake's `sparkles-tests` check) use their own
# `testsDeps` layer on top of `deps3p` and a scoped test fileset, so test/fixture edits
# never invalidate the release CLI layers and server edits never invalidate the unit
# tests.
#
# The binary embeds no UI. With `ui`, the package wraps it so that the server reads the
# UI from the UI's store path at run time (`SPARKLES_UI_DIR`), so a UI change rebuilds
# only the wrapper, and `sparkles` and `sparkles-cli` share the binary and all layers.
{
  lib,
  stdenv,
  stdenvNoCC,
  craneLib,
  installShellFiles,
  makeBinaryWrapper,
  ui ? null,
  # Additional features for a custom build. The standard Cargo defaults already
  # include local embeddings, encrypted repositories and optional OCR runtime support.
  features ? [ ],
}:
let
  featureArgs = lib.optionalString (
    features != [ ]
  ) " --features ${lib.concatStringsSep "," features}";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;
  sources = import ./sources.nix { inherit lib craneLib; };

  # Shared across every layer and variant so `sparkles` and `sparkles-cli` share all
  # intermediate derivations and the unwrapped binary.
  commonArgs = {
    pname = "sparkles";
    inherit version;
    strictDeps = true;
    # Keep the engine's single codegen unit within the hosted image builder's
    # memory limit. All layers must use the same release profile.
    CARGO_PROFILE_RELEASE_DEBUG = "0";
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../Cargo.lock; };
  };

  # Layer 0 depends on Cargo.lock, the manifests and the oxrdfxml source.
  # Test-only dev-dependencies live in `testsDeps` below.
  deps3p = craneLib.buildDepsOnly (
    commonArgs
    // {
      pname = "sparkles-3p";
      dummySrc = sources.workspaceDummySrc;
      buildPhaseCargoCommand = "cargoWithProfile build --locked -p sparkles-server${featureArgs}";
      doCheck = false;
    }
  );

  # Layer 1: foundation crates (vendored crates + workspace crates independent of
  # sparkles-core, including sparkles-owl). Running the exact `-p sparkles-server` command
  # keeps Cargo feature unification identical across all four layers while stubbed upper
  # crates compile in fractions of a second.
  foundationSrc = sources.mkWorkspaceLayerSrc {
    crates = sources.foundationCrates;
  };

  depsFoundation = craneLib.mkCargoDerivation (
    commonArgs
    // {
      pname = "sparkles-deps-foundation";
      src = foundationSrc;
      cargoArtifacts = deps3p;
      buildPhaseCargoCommand = "cargoWithProfile build --locked -p sparkles-server${featureArgs}";
      doCheck = false;
      doInstallCargoArtifacts = true;
    }
  );

  # Layer 2: engine, satellites, and the `sparkles` facade (`sparkles-server` stays stubbed).
  engineSrc = sources.mkWorkspaceLayerSrc {
    crates = sources.foundationCrates ++ sources.engineCrates;
  };

  depsEngine = craneLib.mkCargoDerivation (
    commonArgs
    // {
      pname = "sparkles-deps-engine";
      src = engineSrc;
      cargoArtifacts = depsFoundation;
      buildPhaseCargoCommand = "cargoWithProfile build --locked -p sparkles-server${featureArgs}";
      doCheck = false;
      doInstallCargoArtifacts = true;
    }
  );

  # Decoupled dependency layer for the engine and facade unit tests (`checks.sparkles-tests`),
  # inheriting `deps3p` so shared third-party crates are not compiled twice.
  testsDeps = craneLib.mkCargoDerivation (
    commonArgs
    // {
      pname = "sparkles-tests-deps";
      src = sources.workspaceDummySrc;
      cargoArtifacts = deps3p;
      buildPhaseCargoCommand = "cargoWithProfile test --locked -p sparkles-io -p sparkles-evidence -p sparkles-core -p sparkles --lib --no-run";
      doCheck = false;
      doInstallCargoArtifacts = true;
    }
  );

  testSrc = sources.mkWorkspaceLayerSrc {
    crates = sources.unitTestCrates;
    extraFilesets = [
      ../crates/sparkles-core/tests
      ../testsuite/trix
      ../testsuite/evidence
      ../testsuite/read-receipt
    ];
    extraCopyScript = real: ''
      rm -rf "$out/crates/sparkles-core/tests"
      cp -r --no-preserve=mode "${real}/crates/sparkles-core/tests" "$out/crates/sparkles-core/tests"
      mkdir -p "$out/testsuite"
      cp -r --no-preserve=mode "${real}/testsuite/trix" "${real}/testsuite/evidence" "${real}/testsuite/read-receipt" "$out/testsuite/"
    '';
  };

  # The unit tests of the engine and the facade (the W3C suites need a Jena checkout and
  # are not run here).
  tests = craneLib.cargoTest (
    commonArgs
    // {
      src = testSrc;
      cargoArtifacts = testsDeps;
      cargoTestExtraArgs = "-p sparkles-io -p sparkles-evidence -p sparkles-core -p sparkles --lib";
      doInstallCargoArtifacts = false;
    }
  );

  meta = {
    description = "High-performance RDF/SPARQL database with a Jena/Fuseki-compatible CLI and server";
    homepage = "https://github.com/kclejeune/sparkles";
    license = lib.licenses.asl20;
    mainProgram = "sparkles";
    platforms = lib.platforms.unix;
  };

  # Layer 3: the binary, without the UI (build.rs embeds a placeholder page). It is the
  # same derivation for `sparkles` and `sparkles-cli`.
  serverSrc = sources.mkWorkspaceLayerSrc {
    crates = sources.foundationCrates ++ sources.engineCrates ++ sources.serverCrates;
  };

  bin = craneLib.buildPackage (
    commonArgs
    // {
      pname = "sparkles-cli";
      src = serverSrc;
      cargoArtifacts = depsEngine;

      cargoExtraArgs = "--locked -p sparkles-server${featureArgs}";
      # the unit tests are their own derivation (`tests`)
      doCheck = false;

      # shell completions and man pages (`sparkles completions`, `sparkles man`)
      nativeBuildInputs = [ installShellFiles ];

      # the licenses and notices of the linked crates (Apache-2.0 asks for NOTICE files to
      # travel with the binary); `mise run licenses` regenerates the file
      postInstall = ''
        install -Dm644 ${../THIRD_PARTY_LICENSES.md} $out/share/doc/sparkles/THIRD_PARTY_LICENSES.md
      ''
      # completions, man pages and the OpenAPI description come from the binary itself, so
      # only a build that can run it installs them
      + lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
        installShellCompletion --cmd sparkles \
          --bash <($out/bin/sparkles completions bash) \
          --zsh <($out/bin/sparkles completions zsh) \
          --fish <($out/bin/sparkles completions fish)
        $out/bin/sparkles man --dir man
        installManPage man/*.1
        $out/bin/sparkles openapi > $out/share/doc/sparkles/openapi.json
      '';

      passthru = {
        inherit
          deps3p
          depsFoundation
          depsEngine
          testsDeps
          tests
          ;
        cargoArtifacts = deps3p;
      };

      inherit meta;
    }
  );
in
if ui == null then
  bin
else
  # The binary with the UI: a wrapper that points `SPARKLES_UI_DIR` at the UI build, and
  # the licenses of the npm packages in it (written by the UI build; the check
  # `ui-licenses` compares them with THIRD_PARTY_LICENSES-UI.md)
  stdenvNoCC.mkDerivation {
    pname = "sparkles";
    inherit version;
    nativeBuildInputs = [ makeBinaryWrapper ];
    buildCommand = ''
      mkdir -p $out/bin
      cp -rs --no-preserve=mode ${bin}/share $out/share
      makeBinaryWrapper ${bin}/bin/sparkles $out/bin/sparkles \
        --set-default SPARKLES_UI_DIR ${ui}
      install -Dm644 ${ui}/licenses.txt $out/share/doc/sparkles/THIRD_PARTY_LICENSES-UI.md
    '';
    passthru = {
      inherit
        deps3p
        depsFoundation
        depsEngine
        testsDeps
        tests
        ui
        ;
      cargoArtifacts = deps3p;
      unwrapped = bin;
    };
    inherit meta;
  }

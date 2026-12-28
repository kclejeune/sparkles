# The JVM bindings (spec docs/specs/P04-jvm-bindings.md).
#
# `ffi` is the native library (crates/sparkles-ffi), built in two Crane layers from the
# crate's own Cargo.lock (`ffiDeps` for third-party crates, then `ffi` for the binding's
# transitive `binding-deps` workspace closure), with the Kotlin bindings that its
# uniffi-bindgen generates in share/uniffi. `jar` is the sparkles-jena jar, built by
# Gradle from jvm/ with the host's library inside. Its Maven dependencies come from
# nix/jvm-deps.json, which `mise run jvm:nix-deps` refreshes. `check` runs the library's
# tests (Jena's contract tests among them) and the Java sample's.
{
  lib,
  stdenv,
  runCommandLocal,
  craneLib,
  gradle_9,
  jdk17_headless,
}:
let
  crate = (lib.importTOML ../crates/sparkles-ffi/Cargo.toml).package;
  sources = import ./sources.nix { inherit lib craneLib; };
  # Gradle runs on Java 17, which is the toolchain the build asks for
  gradle = gradle_9.override { java = jdk17_headless; };
  libName = "libsparkles_ffi${stdenv.hostPlatform.extensions.sharedLibrary}";

  # Askama generates relative include paths from UniFFI's source files
  # to the canonical location of askama.toml. Keep both in one real
  # directory so that traversing .. never crosses a Crane symlink.
  ffiVendor = craneLib.vendorCargoDeps { cargoLock = ../crates/sparkles-ffi/Cargo.lock; };
  ffiVendorDir = runCommandLocal "sparkles-ffi-vendor" { } ''
    mkdir -p "$out"
    substitute "${ffiVendor}/config.toml" "$out/config.toml" --replace-fail "${ffiVendor}" "$out"
    for registry in "${ffiVendor}"/*/; do
      dest="$out/$(basename "$registry")"
      mkdir -p "$dest"
      for crate in "$registry"*; do
        case "$(basename "$crate")" in
          uniffi_bindgen-*) cp -RL "$crate" "$dest/" ;;
          *) ln -s "$crate" "$dest/" ;;
        esac
      done
    done
  '';

  ffiCommonArgs = {
    pname = "sparkles-ffi";
    inherit (crate) version;
    strictDeps = true;
    sourceRoot = "source/crates/sparkles-ffi";
    cargoVendorDir = ffiVendorDir;
    # Keep the generator's features out of the cdylib in both layers. Crane installs
    # the library and binary from the combined Cargo build log.
    buildPhaseCargoCommand = ''
      cargoBuildLog=$(mktemp cargoBuildLogXXXX.json)
      cargoWithProfile build --locked -p sparkles-ffi --lib --message-format json-render-diagnostics > "$cargoBuildLog"
      cargoWithProfile build --locked -p sparkles-ffi-bindgen --message-format json-render-diagnostics >> "$cargoBuildLog"
    '';
  };

  ffiDeps = craneLib.buildDepsOnly (
    ffiCommonArgs
    // {
      dummySrc = sources.mkBindingDummySrc {
        bindingCrate = "sparkles-ffi";
        cargoLock = ../crates/sparkles-ffi/Cargo.lock;
      };
      doCheck = false;
    }
  );

  ffiSrc = sources.mkBindingSrc {
    bindingCrate = "sparkles-ffi";
    cargoLock = ../crates/sparkles-ffi/Cargo.lock;
  };

  ffi = craneLib.buildPackage (
    ffiCommonArgs
    // {
      src = ffiSrc;
      postPatch = sources.bindingExampleStubs ffiDeps.src;
      cargoArtifacts = ffiDeps;
      # the crate's tests run in `mise run jvm:rust-test`; the jar's check exercises the library
      doCheck = false;

      postInstall = ''
        $out/bin/uniffi-bindgen generate --library $out/lib/${libName} --language kotlin \
          --no-format --metadata-no-deps --config bindgen.toml \
          --out-dir $out/share/uniffi
      '';

      passthru = {
        cargoArtifacts = ffiDeps;
      };

      meta = {
        description = "The native library of the Sparkles JVM bindings";
        homepage = "https://github.com/kclejeune/sparkles";
        license = lib.licenses.asl20;
        platforms = lib.platforms.unix;
      };
    }
  );

  jar = stdenv.mkDerivation (finalAttrs: {
    pname = "sparkles-jena";
    version = lib.removePrefix "version=" (
      lib.head (
        lib.filter (l: lib.hasPrefix "version=" l) (
          lib.splitString "\n" (builtins.readFile ../jvm/gradle.properties)
        )
      )
    );

    # Only the check compiles the shared HTTP client fixtures and contract tests.
    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions (
        [
          ../LICENSE
          (lib.fileset.difference ../jvm (
            lib.fileset.unions (
              [
                (lib.fileset.maybeMissing ../jvm/build)
                (lib.fileset.maybeMissing ../jvm/.gradle)
                (lib.fileset.maybeMissing ../jvm/.kotlin)
                (lib.fileset.maybeMissing ../jvm/sparkles-jena/build)
                (lib.fileset.maybeMissing ../jvm/sample-java/build)
                (lib.fileset.maybeMissing ../jvm/sparkles-jena-natives/build)
                (lib.fileset.maybeMissing ../jvm/sparkles-jena-all/build)
              ]
              ++ lib.optionals (!finalAttrs.doCheck) [
                ../jvm/sparkles-jena/src/test
                ../jvm/sparkles-jena/testing
                ../jvm/sample-java/src/test
              ]
            )
          ))
        ]
        ++ lib.optional finalAttrs.doCheck ../testsuite/jena-clients
      );
    };
    sourceRoot = "${finalAttrs.src.name}/jvm";

    nativeBuildInputs = [ gradle ];

    mitmCache = gradle.fetchDeps {
      pkg = finalAttrs.finalPackage;
      data = ./jvm-deps.json;
    };
    # the MITM cache's proxy listens on a local port
    __darwinAllowLocalNetworking = true;

    gradleFlags = [
      "-Psparkles.nativeLib=${ffi}/lib/${libName}"
      "-Psparkles.bindings=${ffi}/share/uniffi"
      "-Dfile.encoding=utf-8"
      # nixpkgs' nixDownloadDeps task reads the projects' configurations when it runs
      "--no-configuration-cache"
    ];
    gradleBuildTask = ":sparkles-jena:assemble :sparkles-jena-natives:assemble :sparkles-jena-all:assemble";
    # everything the build and the tests resolve, for the update script
    gradleUpdateTask = "nixDownloadDeps :sparkles-jena:assemble :sparkles-jena-natives:assemble :sparkles-jena-all:assemble :sparkles-jena:testClasses :sample-java:testClasses";
    gradleCheckTask = ":sparkles-jena:test :sparkles-jena:testUniffi :sample-java:test";
    doCheck = false;

    installPhase = ''
      runHook preInstall
      mkdir -p $out/share/java
      cp sparkles-jena/build/libs/sparkles-jena-${finalAttrs.version}.jar $out/share/java/
      cp sparkles-jena/build/libs/sparkles-jena-${finalAttrs.version}-sources.jar $out/share/java/
      cp sparkles-jena/build/libs/sparkles-jena-${finalAttrs.version}-javadoc.jar $out/share/java/
      cp sparkles-jena-natives/build/libs/*.jar $out/share/java/
      cp sparkles-jena-all/build/libs/*.jar $out/share/java/
      runHook postInstall
    '';

    passthru = { inherit ffi; };

    meta = {
      description = "Apache Jena's DatasetGraph backed by Sparkles (the JVM bindings), with the host's native library";
      homepage = "https://github.com/kclejeune/sparkles";
      license = lib.licenses.asl20;
      platforms = lib.platforms.unix;
      sourceProvenance = with lib.sourceTypes; [
        fromSource
        # the Maven dependencies in the MITM cache
        binaryBytecode
      ];
    };
  });
in
{
  inherit ffi jar;
  # the jar's build with its tests and the Java sample's tests as its check phase
  check = jar.overrideAttrs { doCheck = true; };
}

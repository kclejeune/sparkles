# The formatter for the browser (crates/sparkles-fmt-wasm): the WebAssembly module and its
# JavaScript bindings, as scripts/build-fmt-wasm.sh builds them for `mise run ui:wasm`. The
# UI package builds them in when given them (`fmtWasm`); without them the UI formats
# through POST /api/v1/tools/format.
#
# Like nix/package.nix, the build is in two layers (crane): the dependencies, compiled for
# wasm32-unknown-unknown with the `fmt-wasm` profile from the manifests and Cargo.lock
# alone, then the script, which compiles the workspace crates and runs wasm-bindgen. The
# script's source has every workspace crate stubbed but the formatter, its WebAssembly
# crate, the SHACLC parser it calls and the vendored crates, so an edit to another
# crate, tests, or fuzz targets changes neither layer.
{
  lib,
  craneLib,
  rustPlatform,
  buildWasmBindgenCli,
  fetchCrate,
  removeReferencesTo,
}:
let
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;
  sources = import ./sources.nix { inherit lib craneLib; };
  # the wasm-bindgen CLI must be the version of the wasm-bindgen crate in Cargo.lock
  locked =
    (lib.findFirst (p: p.name == "wasm-bindgen") null (lib.importTOML ../Cargo.lock).package).version;
  wasm-bindgen-cli = buildWasmBindgenCli rec {
    src = fetchCrate {
      pname = "wasm-bindgen-cli";
      version = "0.2.130";
      hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
    };
    cargoDeps = rustPlatform.fetchCargoVendor {
      inherit src;
      inherit (src) pname version;
      hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
    };
  };

  commonArgs = {
    pname = "sparkles-fmt-wasm";
    inherit version;
    strictDeps = true;
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../Cargo.lock; };
    # the script's target and profile (the profile is in the workspace's Cargo.toml)
    CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
    CARGO_PROFILE = "fmt-wasm";
    doCheck = false;
  };

  cargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      dummySrc = sources.workspaceDummySrc;
      buildPhaseCargoCommand = "cargoWithProfile build --locked -p sparkles-fmt-wasm";
    }
  );

  # The workspace with every crate stubbed except the formatter, its WebAssembly crate,
  # the SHACLC parser, and the vendored crates (excluding tests and fuzz targets).
  src = sources.mkWorkspaceLayerSrc {
    crates = sources.fmtWasmCrates;
    extraFilesets = [ ../scripts/build-fmt-wasm.sh ];
    extraCopyScript = real: ''
      mkdir -p "$out/scripts"
      cp --no-preserve=mode "${real}/scripts/build-fmt-wasm.sh" "$out/scripts/"
    '';
  };
in
assert lib.assertMsg (wasm-bindgen-cli.version == locked)
  "nix/fmt-wasm.nix builds wasm-bindgen-cli ${wasm-bindgen-cli.version} but Cargo.lock has wasm-bindgen ${locked}: update its version and hashes";
craneLib.mkCargoDerivation (
  commonArgs
  // {
    inherit cargoArtifacts src;

    nativeBuildInputs = [
      wasm-bindgen-cli
      removeReferencesTo
    ];

    # the script writes the module and its bindings to $out
    buildPhaseCargoCommand = ''bash scripts/build-fmt-wasm.sh "$out"'';
    installPhaseCommand = "";
    # The module's panic messages name the store paths of the vendored sources and of the
    # standard library's, which would pull every crate's sources and the Rust toolchain into
    # the closure of the UI, the server package and the container images.
    postInstall = ''
      find "$out" -type f -exec remove-references-to \
        -t ${commonArgs.cargoVendorDir} -t ${craneLib.rustc} '{}' +
    '';
    disallowedReferences = [
      commonArgs.cargoVendorDir
      craneLib.rustc
    ];
    doInstallCargoArtifacts = false;

    passthru = { inherit cargoArtifacts; };

    meta = {
      description = "The Sparkles formatter for the browser (WebAssembly)";
      license = lib.licenses.asl20;
    };
  }
)

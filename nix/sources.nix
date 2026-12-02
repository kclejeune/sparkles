# Shared `lib.fileset` definitions and Crane source-layering helpers for Sparkles.
#
# Keeping every crate's runtime fileset and manifest-only fileset in one place ensures:
# - Non-Rust changes (docs, UI, JS/JVM code, test suites, examples, benchmarks, fuzz
#   targets) never invalidate Rust derivations.
# - Each Crane layer overlays only the real crates belonging to that layer (and lower
#   layers) onto a shared `mkDummySrc` base, preserving identical workspace layout, root
#   `Cargo.toml`, and stubbed `[[example]]`/`[[test]]` targets across all layers so Cargo
#   reuses compiled artifacts without recompiling unchanged lower tiers.
# - Each language binding (`sparkles-py`, `sparkles-ffi`, `sparkles-node`) receives only
#   its transitive `binding-deps` crate closure (excluding `sparkles-server`,
#   `sparkles-fmt-wasm`, unrelated server-only crates, and tests/examples).
{
  lib,
  craneLib ? null,
}:
let
  # Crates under `crates/` that are their own excluded Cargo workspaces (see root Cargo.toml).
  excludedWorkspaceCrates = [
    "sparkles-py"
    "sparkles-ffi"
    "sparkles-node"
  ];

  cratesDirEntries = builtins.readDir ../crates;

  workspaceCrateNames = lib.filter (
    name: cratesDirEntries.${name} == "directory" && !(lib.elem name excludedWorkspaceCrates)
  ) (builtins.attrNames cratesDirEntries);

  # Non-`src/` runtime assets embedded or required at compile time by specific crates.
  crateExtraRuntimePaths = {
    sparkles = [ ../crates/sparkles/resources ];
    sparkles-reasoner = [
      ../crates/sparkles-reasoner/rules
      ../crates/sparkles-reasoner/diagnostics
      ../crates/sparkles-reasoner/vocab
    ];
    sparkles-ffi = [
      ../crates/sparkles-ffi/bindgen.toml
      ../crates/sparkles-ffi/uniffi.toml
    ];
  };

  # Only the manifest and target-discovery entrypoints that `craneLib.mkDummySrc` inspects.
  # Editing non-entrypoint source files, tests, examples, benches, docs, or unrelated
  # crates leaves this fileset — and every dependency-only layer built from it — unchanged.
  crateManifestFileset =
    name:
    lib.fileset.unions [
      (../crates + "/${name}/Cargo.toml")
      (lib.fileset.maybeMissing (../crates + "/${name}/src/lib.rs"))
      (lib.fileset.maybeMissing (../crates + "/${name}/src/main.rs"))
      (lib.fileset.maybeMissing (../crates + "/${name}/src/bin"))
    ];

  # Runtime sources of a single crate: manifest, `src/`, optional `build.rs`, and any
  # embedded runtime assets, strictly excluding `tests/`, `examples/`, `benches/`, `fuzz/`,
  # `proptest-regressions/`, and `target/`.
  crateRuntimeFileset =
    name:
    lib.fileset.unions (
      [
        (../crates + "/${name}/Cargo.toml")
        (../crates + "/${name}/src")
        (lib.fileset.maybeMissing (../crates + "/${name}/build.rs"))
      ]
      ++ (crateExtraRuntimePaths.${name} or [ ])
    );

  vendorManifestFileset = lib.fileset.unions [
    ../vendor/spargebra/Cargo.toml
    ../vendor/spargebra/src/lib.rs
  ];

  vendorSourceFileset = lib.fileset.unions [
    ../vendor/spargebra/Cargo.toml
    ../vendor/spargebra/src
  ];

  # Minimal root-workspace fileset for `craneLib.mkDummySrc` / `buildDepsOnly`.
  workspaceDepsSrc = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions (
      [
        ../Cargo.toml
        ../Cargo.lock
        vendorManifestFileset
      ]
      ++ map crateManifestFileset workspaceCrateNames
    );
  };

  # Shared dummy workspace source with every workspace crate and `vendor/spargebra` stubbed.
  workspaceDummySrc = craneLib.mkDummySrc {
    src = workspaceDepsSrc;
    cargoLock = ../Cargo.lock;
  };

  # Layer 1 (foundation): all upstream and independent crates used by `sparkles-server`
  # that do not depend on `sparkles-core`. Editing `sparkles-core`, satellites, `sparkles`,
  # or `sparkles-server` hits this layer in the cache and skips compiling `sparkles-owl`
  # (`codegen-units = 1`), `sparkles-fmt`, `sparkles-embed`, `sparkles-office`, etc.
  foundationCrates = [
    "sparkles-budget"
    "sparkles-alloc"
    "sparkles-shaclc"
    "sparkles-owl"
    "sparkles-fmt"
    "sparkles-modelstore"
    "sparkles-embed"
    "sparkles-office"
    "sparkles-memory-import"
    "sparkles-client"
  ];

  # Layer 2 (engine): `sparkles-core`, its satellite crates, and the `sparkles` facade.
  # Editing `sparkles-server` hits Layers 0, 1, and 2 in the cache and recompiles only
  # `sparkles-server` plus final linking.
  engineCrates = [
    "sparkles-core"
    "sparkles-backup"
    "sparkles-graphql"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
  ];

  # Layer 3 (server): the server and CLI binary crate.
  serverCrates = [ "sparkles-server" ];

  # Transitive workspace dependency closure shared by the language bindings
  # (`sparkles-py`, `sparkles-ffi`, `sparkles-node`), mirroring `binding-deps` in mise.toml.
  bindingDepCrates = [
    "sparkles-alloc"
    "sparkles-budget"
    "sparkles-shaclc"
    "sparkles-owl"
    "sparkles-fmt"
    "sparkles-core"
    "sparkles-backup"
    "sparkles-graphql"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
  ];

  # Overlay the real files of `crates` (and optionally `vendor/spargebra` plus extra
  # filesets) onto the shared root-workspace `mkDummySrc` base.
  #
  # Replacing a crate removes only its dummy `Cargo.toml`, `src`, and `build.rs`, keeping
  # any stubbed `examples/` or `tests/` files that `mkDummySrc` created for explicit
  # `[[example]]`/`[[test]]` declarations so Cargo parses every real `Cargo.toml` without
  # pulling real `examples/` or `tests/` into release derivations.
  mkWorkspaceLayerSrc =
    {
      crates,
      includeVendor ? true,
      extraFilesets ? [ ],
      extraCopyScript ? (_real: ""),
    }:
    let
      real = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions (
          [ ../Cargo.toml ]
          ++ lib.optional includeVendor vendorSourceFileset
          ++ map crateRuntimeFileset crates
          ++ extraFilesets
        );
      };
      overlayCrate = name: ''
        rm -rf "$out/crates/${name}/Cargo.toml" "$out/crates/${name}/src" "$out/crates/${name}/build.rs"
        cp -r --no-preserve=mode "${real}/crates/${name}/." "$out/crates/${name}/"
      '';
    in
    craneLib.mkDummySrc {
      src = workspaceDepsSrc;
      cargoLock = ../Cargo.lock;
      extraDummyScript = ''
        chmod -R u+w "$out"
        rm -f "$out/Cargo.toml"
        cp --no-preserve=mode "${real}/Cargo.toml" "$out/Cargo.toml"
      ''
      + lib.optionalString includeVendor ''
        rm -rf "$out/vendor/spargebra/Cargo.toml" "$out/vendor/spargebra/src"
        cp -r --no-preserve=mode "${real}/vendor/spargebra/." "$out/vendor/spargebra/"
      ''
      + lib.concatMapStrings overlayCrate crates
      + (extraCopyScript real);
    };

  # Dummy source for an excluded binding workspace (`crates/sparkles-ffi` or
  # `crates/sparkles-node`). Places the binding's own Cargo.lock at
  # `crates/<bindingCrate>/Cargo.lock` so `buildDepsOnly` with
  # `sourceRoot = "source/crates/<bindingCrate>"` caches all third-party crates while
  # keeping every workspace crate stubbed.
  mkBindingDummySrc =
    {
      bindingCrate,
      cargoLock,
    }:
    let
      depsSrc = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions (
          [
            ../Cargo.toml
            vendorManifestFileset
            (crateManifestFileset bindingCrate)
          ]
          ++ map crateManifestFileset bindingDepCrates
        );
      };
    in
    craneLib.mkDummySrc {
      src = depsSrc;
      extraDummyScript = ''
        chmod -R u+w "$out"
        cp --no-preserve=mode "${cargoLock}" "$out/crates/${bindingCrate}/Cargo.lock"
      '';
    };

  # Strict runtime source for an excluded binding workspace (`crates/sparkles-ffi`,
  # `crates/sparkles-node`, or `crates/sparkles-py`), containing only its `binding-deps`
  # crate closure, `vendor/spargebra`, root `Cargo.toml`, and the binding crate itself.
  mkBindingSrc =
    {
      bindingCrate,
      cargoLock,
      extraFilesets ? [ ],
    }:
    lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions (
        [
          ../Cargo.toml
          cargoLock
          vendorSourceFileset
          (crateRuntimeFileset bindingCrate)
        ]
        ++ map crateRuntimeFileset bindingDepCrates
        ++ extraFilesets
      );
    };
in
{
  inherit
    excludedWorkspaceCrates
    workspaceCrateNames
    crateManifestFileset
    crateRuntimeFileset
    vendorManifestFileset
    vendorSourceFileset
    workspaceDepsSrc
    workspaceDummySrc
    foundationCrates
    engineCrates
    serverCrates
    bindingDepCrates
    mkWorkspaceLayerSrc
    mkBindingDummySrc
    mkBindingSrc
    ;
}

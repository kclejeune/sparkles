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
#
# When adding a workspace crate or changing a local path dependency in any `Cargo.toml`,
# update the matching crate list(s) below (and `binding-deps` in `mise.toml` when a
# binding's closure changes):
# - `foundationCrates`: workspace crates used by `sparkles-server` with no dependency on
#   `sparkles-core`.
# - `engineCrates`: `sparkles-core`, its satellites, and the `sparkles` facade.
# - `serverCrates`: the server/CLI binary crate (`sparkles-server`).
# - `unitTestCrates`: transitive default-feature and dev-dependency closure of
#   `cargo test -p sparkles-core -p sparkles --lib` (`checks.sparkles-tests`).
# - `bindingDepCrates`: transitive workspace closure shared by `sparkles-py`,
#   `sparkles-ffi`, and `sparkles-node`.
# - `fmtWasmCrates`: transitive workspace closure of `sparkles-fmt-wasm`.
#
# Evaluation-time closure assertions below verify every list against `crates/*/Cargo.toml`
# so an omitted path dependency fails during `nix eval` before compilation starts.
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
  # (`codegen-units = 1`), `sparkles-ontology`, `sparkles-geometry`, `sparkles-text`,
  # `sparkles-graph`, `sparkles-fmt`, `sparkles-embed`, `sparkles-office`, etc.
  foundationCrates = [
    "sparkles-budget"
    "sparkles-alloc"
    "sparkles-shaclc"
    "sparkles-ontology"
    "sparkles-owl"
    "sparkles-geometry"
    "sparkles-text"
    "sparkles-graph"
    "sparkles-fmt"
    "sparkles-modelstore"
    "sparkles-embed"
    "sparkles-office"
    "sparkles-memory-import"
    "sparkles-client"
  ];

  # Layer 2 (engine): `sparkles-core`, its satellite crates (including `sparkles-mapping`,
  # `sparkles-schema`, and `sparkles-incremental`), and the `sparkles` facade.
  # Editing `sparkles-server` hits Layers 0, 1, and 2 in the cache and recompiles only
  # `sparkles-server` plus final linking.
  engineCrates = [
    "sparkles-core"
    "sparkles-mapping"
    "sparkles-schema"
    "sparkles-incremental"
    "sparkles-backup"
    "sparkles-graphql"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
  ];

  # Layer 3 (server): the server and CLI binary crate.
  serverCrates = [ "sparkles-server" ];

  # Transitive default-feature + dev-dependency closure of
  # `cargo test --locked -p sparkles-core -p sparkles --lib` (`checks.sparkles-tests`).
  unitTestCrates = [
    "sparkles-alloc"
    "sparkles-budget"
    "sparkles-ontology"
    "sparkles-geometry"
    "sparkles-text"
    "sparkles-graph"
    "sparkles-core"
    "sparkles-mapping"
    "sparkles-schema"
    "sparkles-incremental"
    "sparkles"
  ];

  # Transitive workspace dependency closure shared by the language bindings
  # (`sparkles-py`, `sparkles-ffi`, `sparkles-node`), mirroring `binding-deps` in mise.toml.
  bindingDepCrates = [
    "sparkles-alloc"
    "sparkles-budget"
    "sparkles-shaclc"
    "sparkles-ontology"
    "sparkles-owl"
    "sparkles-geometry"
    "sparkles-text"
    "sparkles-graph"
    "sparkles-fmt"
    "sparkles-core"
    "sparkles-mapping"
    "sparkles-schema"
    "sparkles-incremental"
    "sparkles-backup"
    "sparkles-graphql"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
  ];

  # Transitive workspace dependency closure of `sparkles-fmt-wasm` (`nix/fmt-wasm.nix`).
  fmtWasmCrates = [
    "sparkles-fmt"
    "sparkles-fmt-wasm"
    "sparkles-shaclc"
  ];

  # Local workspace crate dependencies declared in `crates/<name>/Cargo.toml`.
  workspaceDepsOf =
    {
      includeOptional ? true,
      includeDev ? false,
    }:
    name:
    let
      manifest = lib.importTOML (../crates + "/${name}/Cargo.toml");
      extract =
        attrs:
        lib.pipe attrs [
          (lib.mapAttrsToList (
            depName: spec:
            let
              isAttr = builtins.isAttrs spec;
              pkg = if isAttr && spec ? package then spec.package else depName;
              isOptional = isAttr && (spec.optional or false);
            in
            if (includeOptional || !isOptional) && lib.elem pkg workspaceCrateNames then pkg else null
          ))
          (lib.filter (x: x != null))
        ];
    in
    lib.unique (
      extract (manifest.dependencies or { })
      ++ extract (manifest.build-dependencies or { })
      ++ lib.optionals includeDev (extract (manifest.dev-dependencies or { }))
    );

  missingDeps =
    {
      crates,
      roots ? crates,
      includeOptional ? true,
      includeDev ? false,
    }:
    lib.unique (
      lib.concatMap (
        root:
        lib.filter (dep: !(lib.elem dep crates)) (
          workspaceDepsOf { inherit includeOptional includeDev; } root
        )
      ) roots
    );

  missingFoundation = missingDeps { crates = foundationCrates; };
  missingEngine = missingDeps { crates = foundationCrates ++ engineCrates; };
  missingServer = missingDeps { crates = foundationCrates ++ engineCrates ++ serverCrates; };
  missingUnitTest = lib.unique (
    lib.filter (c: !(lib.elem c unitTestCrates)) [
      "sparkles-core"
      "sparkles"
    ]
    ++ missingDeps {
      crates = unitTestCrates;
      roots = [
        "sparkles-core"
        "sparkles"
      ];
      includeOptional = false;
      includeDev = true;
    }
    ++ missingDeps {
      crates = unitTestCrates;
      roots = unitTestCrates;
      includeOptional = false;
      includeDev = false;
    }
  );
  missingBindingDeps = missingDeps {
    crates = bindingDepCrates;
    roots = excludedWorkspaceCrates ++ bindingDepCrates;
  };
  missingFmtWasm = missingDeps { crates = fmtWasmCrates; };
  overlappingLayers = lib.unique (
    lib.intersectLists foundationCrates engineCrates
    ++ lib.intersectLists foundationCrates serverCrates
    ++ lib.intersectLists engineCrates serverCrates
  );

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
assert lib.assertMsg (overlappingLayers == [ ])
  "nix/sources.nix: crates listed in multiple CLI build layers: ${lib.concatStringsSep ", " overlappingLayers}";
assert lib.assertMsg (
  !(lib.elem "sparkles-core" foundationCrates)
) "nix/sources.nix: sparkles-core belongs in engineCrates, not foundationCrates";
assert lib.assertMsg (missingFoundation == [ ])
  "nix/sources.nix: foundationCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingFoundation}";
assert lib.assertMsg (missingEngine == [ ])
  "nix/sources.nix: foundationCrates ++ engineCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingEngine}";
assert lib.assertMsg (missingServer == [ ])
  "nix/sources.nix: CLI layers are missing workspace dependencies: ${lib.concatStringsSep ", " missingServer}";
assert lib.assertMsg (missingUnitTest == [ ])
  "nix/sources.nix: unitTestCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingUnitTest}";
assert lib.assertMsg (missingBindingDeps == [ ])
  "nix/sources.nix: bindingDepCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingBindingDeps}";
assert lib.assertMsg (missingFmtWasm == [ ])
  "nix/sources.nix: fmtWasmCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingFmtWasm}";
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
    unitTestCrates
    bindingDepCrates
    fmtWasmCrates
    mkWorkspaceLayerSrc
    mkBindingDummySrc
    mkBindingSrc
    ;
}

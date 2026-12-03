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
# Evaluation-time closure assertions below verify every list against root `Cargo.toml`
# and `crates/*/Cargo.toml` — checking declared build roots, top-level and target-specific
# dependency tables, `workspace = true` aliases, and feature-enabled optional dependencies
# — so an omitted local crate fails during `nix eval` before compilation starts.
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

  # Declared build roots checked independently of the overlay lists above so removing a
  # root crate from its overlay list fails evaluation immediately.
  cliRoots = [ "sparkles-server" ];
  unitTestRoots = [
    "sparkles-core"
    "sparkles"
  ];
  bindingRoots = [
    "sparkles-py"
    "sparkles-ffi"
    "sparkles-node"
  ];
  fmtWasmRoots = [ "sparkles-fmt-wasm" ];

  rootManifest = lib.importTOML ../Cargo.toml;
  rootWorkspaceDeps = rootManifest.workspace.dependencies or { };

  allCrateNames = lib.filter (
    name:
    cratesDirEntries.${name} == "directory" && builtins.pathExists (../crates + "/${name}/Cargo.toml")
  ) (builtins.attrNames cratesDirEntries);

  crateManifests = lib.genAttrs allCrateNames (
    name: lib.importTOML (../crates + "/${name}/Cargo.toml")
  );

  # Map Cargo `[package].name` -> directory name under `crates/` for workspace members.
  workspaceCrateDirByPkgName = builtins.listToAttrs (
    map (name: {
      name = crateManifests.${name}.package.name or name;
      value = name;
    }) workspaceCrateNames
  );

  sortUnique = xs: builtins.sort builtins.lessThan (lib.unique xs);

  # Normalize a relative path string from `baseSegments` (relative to the repository root).
  normalizeRelPath =
    baseSegments: relPath:
    let
      rawSegments = lib.filter (s: s != "" && s != ".") (lib.splitString "/" relPath);
      step =
        acc: seg:
        if seg == ".." then
          if acc == [ ] || lib.last acc == ".." then acc ++ [ ".." ] else lib.init acc
        else
          acc ++ [ seg ];
    in
    builtins.foldl' step baseSegments rawSegments;

  workspaceCrateFromPath =
    segments:
    if builtins.length segments == 2 && builtins.head segments == "crates" then
      let
        dir = builtins.elemAt segments 1;
      in
      if lib.elem dir workspaceCrateNames then dir else null
    else
      null;

  # Resolve a single Cargo dependency entry to its local workspace crate directory (or null
  # for non-workspace dependencies), honoring `workspace = true`, `path`, `package`,
  # `optional`, `default-features`, and `features` on both the crate and workspace entries.
  resolveDepEntry =
    crateName: depKey: spec:
    if !(builtins.isAttrs spec) then
      null
    else
      let
        manifest = crateManifests.${crateName};
        isExcluded = lib.elem crateName excludedWorkspaceCrates;
        wsDeps = if isExcluded then (manifest.workspace.dependencies or { }) else rootWorkspaceDeps;
        wsBase =
          if isExcluded then
            [
              "crates"
              crateName
            ]
          else
            [ ];
        useWorkspace = spec.workspace or false;
        rawWsSpec =
          if !useWorkspace then
            null
          else if wsDeps ? ${depKey} then
            wsDeps.${depKey}
          else if (spec ? package) && (wsDeps ? ${spec.package}) then
            wsDeps.${spec.package}
          else
            null;
        wsSpec = if builtins.isAttrs rawWsSpec then rawWsSpec else { };

        targetFromLocalPath =
          if spec ? path then
            workspaceCrateFromPath (normalizeRelPath [ "crates" crateName ] spec.path)
          else
            null;
        targetFromWsPath =
          if wsSpec ? path then workspaceCrateFromPath (normalizeRelPath wsBase wsSpec.path) else null;
        targetFromPkgName =
          let
            candidates = lib.filter (x: x != null) [
              (spec.package or null)
              (wsSpec.package or null)
              depKey
            ];
            matched = lib.findFirst (p: workspaceCrateDirByPkgName ? ${p}) null candidates;
          in
          if matched != null then workspaceCrateDirByPkgName.${matched} else null;

        target =
          if spec ? path then
            targetFromLocalPath
          else if wsSpec ? path then
            targetFromWsPath
          else
            targetFromPkgName;

        wsDefaultFeatures = wsSpec.default-features or true;
        defaultFeatures =
          if !wsDefaultFeatures then (spec.default-features or false) else (spec.default-features or true);
      in
      if target == null then
        null
      else
        {
          key = depKey;
          inherit target defaultFeatures;
          optional = spec.optional or false;
          features = (wsSpec.features or [ ]) ++ (spec.features or [ ]);
        };

  # Local workspace crate dependencies declared in `crates/<name>/Cargo.toml`, including
  # `[dependencies]`, `[build-dependencies]`, `[target.<cfg>.dependencies]`,
  # `[target.<cfg>.build-dependencies]`, and (when `includeDev` is true) top-level and
  # target-specific `dev-dependencies`.
  crateDepsOf =
    {
      includeDev ? false,
    }:
    crateName:
    let
      manifest = crateManifests.${crateName};
      targetTables = builtins.attrValues (manifest.target or { });
      extractTable =
        isDev: attrs:
        lib.filter (x: x != null) (
          lib.mapAttrsToList (
            depKey: spec:
            let
              resolved = resolveDepEntry crateName depKey spec;
            in
            if resolved == null then
              null
            else if isDev then
              resolved // { optional = false; }
            else
              resolved
          ) attrs
        );
      normalTables = [
        (manifest.dependencies or { })
        (manifest.build-dependencies or { })
      ]
      ++ lib.concatMap (t: [
        (t.dependencies or { })
        (t.build-dependencies or { })
      ]) targetTables;
      devTables = lib.optionals includeDev (
        [ (manifest.dev-dependencies or { }) ] ++ map (t: t.dev-dependencies or { }) targetTables
      );
    in
    lib.concatMap (extractTable false) normalTables ++ lib.concatMap (extractTable true) devTables;

  # Expand intra-crate `[features]` references (`dep:<key>`, `<key>/<feat>`, `<key>?/<feat>`,
  # and bare `<key>`) to a fixpoint for `crateName`.
  expandCrateFeatures =
    crateName: seedFeatures:
    let
      featuresTable = crateManifests.${crateName}.features or { };
      explicitDepRefs = sortUnique (
        lib.concatMap (items: map (lib.removePrefix "dep:") (lib.filter (lib.hasPrefix "dep:") items)) (
          builtins.attrValues featuresTable
        )
      );

      expandNames =
        seen:
        let
          next = sortUnique (
            seen
            ++ lib.concatMap (
              f:
              if lib.hasPrefix "dep:" f || lib.hasInfix "?/" f then
                [ ]
              else if lib.hasInfix "/" f then
                let
                  depKey = builtins.head (lib.splitString "/" f);
                in
                lib.optional (featuresTable ? ${depKey}) depKey
              else
                featuresTable.${f} or [ ]
            ) seen
          );
        in
        if next == seen then seen else expandNames next;

      allItems = expandNames (sortUnique seedFeatures);

      enabledOptKeys = sortUnique (
        lib.concatMap (
          item:
          if lib.hasPrefix "dep:" item then
            [ (lib.removePrefix "dep:" item) ]
          else if lib.hasInfix "?/" item then
            [ ]
          else if lib.hasInfix "/" item then
            [ (builtins.head (lib.splitString "/" item)) ]
          else
            lib.optional (!(lib.elem item explicitDepRefs)) item
        ) allItems
      );

      collectDepFeatures =
        sep: items:
        builtins.foldl' (
          acc: item:
          let
            parts = lib.splitString sep item;
            depKey = builtins.head parts;
            depFeat = lib.concatStringsSep sep (builtins.tail parts);
          in
          acc
          // {
            ${depKey} = sortUnique ((acc.${depKey} or [ ]) ++ [ depFeat ]);
          }
        ) { } items;

      weakItems = lib.filter (lib.hasInfix "?/") allItems;
      strongItems = lib.filter (
        item: !(lib.hasPrefix "dep:" item) && !(lib.hasInfix "?/" item) && lib.hasInfix "/" item
      ) allItems;
    in
    {
      inherit enabledOptKeys;
      strongDepFeatures = collectDepFeatures "/" strongItems;
      weakDepFeatures = collectDepFeatures "?/" weakItems;
    };

  # Transitive local workspace crate closure starting from `roots`, propagating `[features]`
  # (default features, explicit dependency features, `dep:<key>`, `<key>/<feat>`,
  # `<key>?/<feat>`, and bare `<key>`) across workspace edges until a fixpoint.
  workspaceClosure =
    {
      roots,
      devRoots ? [ ],
      extraFeatures ? { },
      defaultFeatures ? true,
      includeAllOptional ? false,
    }:
    let
      defaultFeatOf =
        crateName: lib.optional ((crateManifests.${crateName}.features or { }) ? default) "default";

      initialState = builtins.listToAttrs (
        map (root: {
          name = root;
          value = sortUnique (
            lib.optionals defaultFeatures (defaultFeatOf root) ++ (extraFeatures.${root} or [ ])
          );
        }) (sortUnique roots)
      );

      mergeState =
        acc: crateName: feats:
        acc
        // {
          ${crateName} = sortUnique ((acc.${crateName} or [ ]) ++ feats);
        };

      stepState =
        state:
        builtins.foldl' (
          acc: crateName:
          let
            activeFeats = state.${crateName};
            expanded = expandCrateFeatures crateName activeFeats;
            deps = crateDepsOf { includeDev = lib.elem crateName devRoots; } crateName;
            activeDeps = lib.filter (
              d: !d.optional || includeAllOptional || lib.elem d.key expanded.enabledOptKeys
            ) deps;
          in
          builtins.foldl' (
            acc': dep:
            let
              targetFeats =
                lib.optionals dep.defaultFeatures (defaultFeatOf dep.target)
                ++ dep.features
                ++ (expanded.strongDepFeatures.${dep.key} or [ ])
                ++ (expanded.weakDepFeatures.${dep.key} or [ ]);
            in
            mergeState acc' dep.target targetFeats
          ) acc activeDeps
        ) state (builtins.attrNames state);

      fixState =
        state:
        let
          next = stepState state;
        in
        if next == state then state else fixState next;

      finalState = fixState initialState;
    in
    sortUnique (lib.filter (c: lib.elem c workspaceCrateNames) (builtins.attrNames finalState));

  missingFromClosure =
    {
      crates,
      roots,
      devRoots ? [ ],
      extraFeatures ? { },
      defaultFeatures ? true,
      includeAllOptional ? false,
    }:
    lib.filter (dep: !(lib.elem dep crates)) (workspaceClosure {
      inherit
        roots
        devRoots
        extraFeatures
        defaultFeatures
        includeAllOptional
        ;
    });

  engineLayerCrates = foundationCrates ++ engineCrates;
  cliCrates = foundationCrates ++ engineCrates ++ serverCrates;

  missingCliRoots = lib.filter (c: !(lib.elem c serverCrates)) cliRoots;
  missingBindingRoots = lib.filter (c: !(lib.elem c excludedWorkspaceCrates)) bindingRoots;
  missingFoundation = missingFromClosure {
    crates = foundationCrates;
    roots = foundationCrates;
    includeAllOptional = true;
  };
  missingEngine = missingFromClosure {
    crates = engineLayerCrates;
    roots = engineLayerCrates;
    includeAllOptional = true;
  };
  missingServer = missingFromClosure {
    crates = cliCrates;
    roots = cliRoots ++ cliCrates;
    includeAllOptional = true;
  };
  missingUnitTest = missingFromClosure {
    crates = unitTestCrates;
    roots = unitTestRoots;
    devRoots = unitTestRoots;
  };
  missingBindingDeps = missingFromClosure {
    crates = bindingDepCrates;
    roots = bindingRoots;
    extraFeatures = {
      sparkles-ffi = [ "bindgen" ];
    };
  };
  missingFmtWasm = missingFromClosure {
    crates = fmtWasmCrates;
    roots = fmtWasmRoots;
  };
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
assert lib.assertMsg (missingCliRoots == [ ])
  "nix/sources.nix: serverCrates is missing declared CLI build roots: ${lib.concatStringsSep ", " missingCliRoots}";
assert lib.assertMsg (missingBindingRoots == [ ])
  "nix/sources.nix: excludedWorkspaceCrates is missing declared binding roots: ${lib.concatStringsSep ", " missingBindingRoots}";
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

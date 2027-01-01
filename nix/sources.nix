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
# - `coreCrates`: only `sparkles-core`.
# - `engineCrates`: the satellites of `sparkles-core` and the `sparkles` facade.
# - `serverCrates`: the server stack, CLI library and executable.
# - `unitTestCrates`: transitive default-feature and dev-dependency closure of
#   `cargo test -p sparkles-core -p sparkles --lib` (`checks.sparkles-tests`).
# - `bindingDepCrates`: transitive workspace closure shared by `sparkles-py`,
#   `sparkles-ffi`, and `sparkles-node`.
# - `fmtWasmCrates`: transitive workspace closure of `sparkles-fmt-wasm`.
# - `desktopDepCrates`: transitive workspace closure of `desktop/src-tauri`.
#
# Evaluation-time closure assertions below verify every list against root `Cargo.toml`,
# `crates/*/Cargo.toml`, and `desktop/src-tauri/Cargo.toml` — checking declared build
# roots, top-level and target-specific dependency tables, `workspace = true` aliases, and
# feature-enabled optional dependencies — so an omitted local crate fails during `nix eval`
# before compilation starts.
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
      ../crates/sparkles-ffi/bindgen/Cargo.toml
      ../crates/sparkles-ffi/bindgen/src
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

  # Only standalone modules declared with `#[cfg(test)] mod ...;` in sparkles-core.
  # Keep this list explicit. A name ending in tests.rs is not proof that the file
  # is unused by production code, a build script or an include! macro.
  coreTestModules = lib.fileset.unions [
    ../crates/sparkles-core/src/migrate/path_tests.rs
    ../crates/sparkles-core/src/migrate/recovery_tests.rs
    ../crates/sparkles-core/src/replication/v2/tests.rs
    ../crates/sparkles-core/src/sparql/access_tests.rs
    ../crates/sparkles-core/src/sparql/algoexport/tests.rs
    ../crates/sparkles-core/src/sparql/callback_guard_tests.rs
    ../crates/sparkles-core/src/sparql/charset_answer_tests.rs
    ../crates/sparkles-core/src/sparql/charsets_tests.rs
    ../crates/sparkles-core/src/sparql/costcal_tests.rs
    ../crates/sparkles-core/src/sparql/depth_tests.rs
    ../crates/sparkles-core/src/sparql/exists_tests.rs
    ../crates/sparkles-core/src/sparql/exprcache_tests.rs
    ../crates/sparkles-core/src/sparql/graph_group_tests.rs
    ../crates/sparkles-core/src/sparql/group_tests.rs
    ../crates/sparkles-core/src/sparql/halfjoin_distinct_tests.rs
    ../crates/sparkles-core/src/sparql/indexjoin_tests.rs
    ../crates/sparkles-core/src/sparql/join_tests.rs
    ../crates/sparkles-core/src/sparql/joinorder_tests.rs
    ../crates/sparkles-core/src/sparql/keyprobe_tests.rs
    ../crates/sparkles-core/src/sparql/keyset_count_tests.rs
    ../crates/sparkles-core/src/sparql/output/native/tests.rs
    ../crates/sparkles-core/src/sparql/output/tests.rs
    ../crates/sparkles-core/src/sparql/output/text/tests.rs
    ../crates/sparkles-core/src/sparql/page_ownership_tests.rs
    ../crates/sparkles-core/src/sparql/pattern_tests.rs
    ../crates/sparkles-core/src/sparql/plan_fidelity_tests.rs
    ../crates/sparkles-core/src/sparql/plan_refs_tests.rs
    ../crates/sparkles-core/src/sparql/query_memory/child_tests.rs
    ../crates/sparkles-core/src/sparql/reach_agg_tests.rs
    ../crates/sparkles-core/src/sparql/results/cache_tests.rs
    ../crates/sparkles-core/src/sparql/results/chunk_ownership_tests.rs
    ../crates/sparkles-core/src/sparql/results/direct_wire_tests.rs
    ../crates/sparkles-core/src/sparql/results/encode/tests.rs
    ../crates/sparkles-core/src/sparql/results/output_boundary_tests.rs
    ../crates/sparkles-core/src/sparql/results/rowout/tests.rs
    ../crates/sparkles-core/src/sparql/sample_tests.rs
    ../crates/sparkles-core/src/sparql/stats_tests.rs
    ../crates/sparkles-core/src/sparql/strfilter_tests.rs
    ../crates/sparkles-core/src/sparql/strict_decode_tests.rs
    ../crates/sparkles-core/src/sparql/strict_decode_w2_tests.rs
    ../crates/sparkles-core/src/sparql/tests.rs
    ../crates/sparkles-core/src/store/bound_read_source/tests.rs
    ../crates/sparkles-core/src/store/branch_ops_tests.rs
    ../crates/sparkles-core/src/store/branch_tests.rs
    ../crates/sparkles-core/src/store/bulk_runs_tests.rs
    ../crates/sparkles-core/src/store/change_request_tests.rs
    ../crates/sparkles-core/src/store/close_tests.rs
    ../crates/sparkles-core/src/store/compaction_tests.rs
    ../crates/sparkles-core/src/store/configuration_history/tests.rs
    ../crates/sparkles-core/src/store/control_tests.rs
    ../crates/sparkles-core/src/store/evidence_view/tests.rs
    ../crates/sparkles-core/src/store/family_log/tests.rs
    ../crates/sparkles-core/src/store/family_tests.rs
    ../crates/sparkles-core/src/store/gate_tests.rs
    ../crates/sparkles-core/src/store/group_index_tests.rs
    ../crates/sparkles-core/src/store/history_flight_tests.rs
    ../crates/sparkles-core/src/store/holds_tests.rs
    ../crates/sparkles-core/src/store/index_format_tests.rs
    ../crates/sparkles-core/src/store/lock_tests.rs
    ../crates/sparkles-core/src/store/managed_history/tests.rs
    ../crates/sparkles-core/src/store/managed_tests.rs
    ../crates/sparkles-core/src/store/mem_history_tests.rs
    ../crates/sparkles-core/src/store/memory_branch_tests.rs
    ../crates/sparkles-core/src/store/par_blocks_tests.rs
    ../crates/sparkles-core/src/store/preflight_tests.rs
    ../crates/sparkles-core/src/store/publish_tests.rs
    ../crates/sparkles-core/src/store/stored_nodes_tests.rs
    ../crates/sparkles-core/src/store/wal/frames_tests.rs
    ../crates/sparkles-core/src/stored/metric/tests.rs
    ../crates/sparkles-core/src/stored/tests.rs
  ];

  # Runtime sources of a single crate: manifest, `src/`, optional `build.rs`, and any
  # embedded runtime assets, strictly excluding `tests/`, `examples/`, `benches/`, `fuzz/`,
  # `proptest-regressions/`, and `target/`.
  crateRuntimeFileset =
    name:
    let
      src = ../crates + "/${name}/src";
    in
    lib.fileset.unions (
      [
        (../crates + "/${name}/Cargo.toml")
        (if name == "sparkles-core" then lib.fileset.difference src coreTestModules else src)
        (lib.fileset.maybeMissing (../crates + "/${name}/build.rs"))
      ]
      ++ (crateExtraRuntimePaths.${name} or [ ])
    );

  # The patched crates under `vendor/` that `[patch.crates-io]` names.
  vendoredCrates = [
    "spargebra"
    "oxrdfxml"
  ];

  vendorManifestFileset = lib.fileset.unions (
    lib.concatMap (name: [
      (../vendor + "/${name}/Cargo.toml")
      (../vendor + "/${name}/src/lib.rs")
    ]) vendoredCrates
  );

  # Registry crates compile against these patches even in dependency-only
  # builds. In particular, oxrdfio imports the parser and writer from oxrdfxml.
  thirdPartyVendoredCrates = [ "oxrdfxml" ];

  realVendorScript = lib.concatMapStrings (
    name:
    let
      root = ../vendor + "/${name}";
      real = lib.fileset.toSource {
        inherit root;
        fileset = lib.fileset.unions [
          (root + "/Cargo.toml")
          (root + "/src")
        ];
      };
    in
    ''
      chmod -R u+w "$out/vendor"
      rm -rf "$out/vendor/${name}"
      cp -r --no-preserve=mode "${real}" "$out/vendor/${name}"
    ''
  ) thirdPartyVendoredCrates;

  vendorSourceFileset = lib.fileset.unions (
    lib.concatMap (name: [
      (../vendor + "/${name}/Cargo.toml")
      (../vendor + "/${name}/src")
    ]) vendoredCrates
  );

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

  # Workspace crates and spargebra stay stubbed. Registry dependencies
  # need the real oxrdfxml implementation in this layer.
  workspaceDummySrc = craneLib.mkDummySrc {
    src = workspaceDepsSrc;
    cargoLock = ../Cargo.lock;
    extraDummyScript = realVendorScript;
  };

  # Layer 1 (foundation): all upstream and independent crates used by `sparkles-server`
  # that do not depend on `sparkles-core`. Editing `sparkles-core`, satellites, `sparkles`,
  # or `sparkles-server` hits this layer in the cache and skips compiling `sparkles-owl`
  # (`codegen-units = 1`), `sparkles-ontology`, `sparkles-geometry`, `sparkles-text`,
  # `sparkles-graph`, `sparkles-fmt`, `sparkles-embed`, `sparkles-office`, etc.
  foundationCrates = [
    "sparkles-tls"
    "sparkles-budget"
    "sparkles-alloc"
    "sparkles-shaclc"
    "sparkles-ontology"
    "sparkles-io"
    "sparkles-otel"
    "sparkles-evidence"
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
    "sparkles-bolt"
    "sparkles-openapi"
    "sparkles-lsp"
  ];

  # Layer 2 compiles the core with the server's features, before its dependents.
  coreCrates = [ "sparkles-core" ];

  # Layer 3 adds the satellite crates and the `sparkles` facade.
  engineCrates = [
    "sparkles-mapping"
    "sparkles-schema"
    "sparkles-incremental"
    "sparkles-backup"
    "sparkles-graphql"
    "sparkles-cypher"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
  ];

  # Layer 4 (server): the server runtime, HTTP router/handlers, MCP, assist
  # (ingest/GraphRAG/ask/explain), and CLI binary crate.
  serverCrates = [
    "sparkles-runtime"
    "sparkles-http"
    "sparkles-mcp"
    "sparkles-assist"
    "sparkles-cli"
    "sparkles-server"
  ];

  # Transitive default-feature + dev-dependency closure of
  # `cargo test --locked -p sparkles-io -p sparkles-evidence -p sparkles-core -p sparkles --lib`
  # (`checks.sparkles-tests`).
  unitTestCrates = [
    "sparkles-tls"
    "sparkles-alloc"
    "sparkles-budget"
    "sparkles-ontology"
    "sparkles-io"
    "sparkles-evidence"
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
    "sparkles-tls"
    "sparkles-alloc"
    "sparkles-budget"
    "sparkles-shaclc"
    "sparkles-ontology"
    "sparkles-io"
    "sparkles-evidence"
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
    "sparkles-binding-support"
    "sparkles"
  ];

  # Transitive workspace dependency closure of `sparkles-fmt-wasm` (`nix/fmt-wasm.nix`).
  fmtWasmCrates = [
    "sparkles-fmt"
    "sparkles-fmt-wasm"
    "sparkles-shaclc"
  ];

  # Transitive workspace dependency closure of `desktop/src-tauri` (`nix/desktop.nix`).
  desktopDepCrates = [
    "sparkles-tls"
    "sparkles-budget"
    "sparkles-shaclc"
    "sparkles-ontology"
    "sparkles-io"
    "sparkles-evidence"
    "sparkles-owl"
    "sparkles-geometry"
    "sparkles-text"
    "sparkles-graph"
    "sparkles-fmt"
    "sparkles-modelstore"
    "sparkles-office"
    "sparkles-memory-import"
    "sparkles-backup"
    "sparkles-client"
    "sparkles-openapi"
    "sparkles-lsp"
    "sparkles-core"
    "sparkles-mapping"
    "sparkles-schema"
    "sparkles-incremental"
    "sparkles-graphql"
    "sparkles-cypher"
    "sparkles-shacl"
    "sparkles-shex"
    "sparkles-reasoner"
    "sparkles"
    "sparkles-runtime"
    "sparkles-http"
    "sparkles-mcp"
    "sparkles-assist"
  ];

  # Declared build roots checked independently of the overlay lists above so removing a
  # root crate from its overlay list fails evaluation immediately.
  cliRoots = [ "sparkles-server" ];
  unitTestRoots = [
    "sparkles-io"
    "sparkles-evidence"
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

  # Effective Rust edition of a crate, resolving `edition.workspace = true` against its
  # workspace manifest and defaulting to 2015 (Cargo's default).
  crateEditionOf =
    crateName:
    let
      manifest = crateManifests.${crateName};
      isExcluded = lib.elem crateName excludedWorkspaceCrates;
      wsManifest = if isExcluded then manifest else rootManifest;
      rawEdition = manifest.package.edition or "2015";
      resolvedEdition =
        if builtins.isAttrs rawEdition && (rawEdition.workspace or false) then
          wsManifest.workspace.package.edition or "2015"
        else
          rawEdition;
    in
    if builtins.isInt resolvedEdition then
      resolvedEdition
    else if builtins.isString resolvedEdition && builtins.match "[0-9]+" resolvedEdition != null then
      lib.toIntBase10 resolvedEdition
    else
      2015;

  # Tokenize and parse a Cargo `[target.<spec>.*]` key (`cfg(...)` expression or bare
  # target triple). Unknown or malformed predicates yield `{ kind = "unknown"; }`, which
  # evaluates conservatively to `true` at the top level.
  tokenizeCfg =
    str:
    let
      len = builtins.stringLength str;
      charAt = i: builtins.substring i 1 str;
      isSpace = c: c == " " || c == "\t" || c == "\n" || c == "\r";
      isIdentStart = c: builtins.match "[A-Za-z_]" c != null;
      isIdentCont = c: builtins.match "[A-Za-z0-9_]" c != null;
      scanIdentEnd = i: if i < len && isIdentCont (charAt i) then scanIdentEnd (i + 1) else i;
      scanIdent =
        i:
        let
          isRaw = charAt i == "r" && i + 1 < len && charAt (i + 1) == "#";
          start = if isRaw then i + 2 else i;
        in
        if start < len && isIdentStart (charAt start) then
          let
            end = scanIdentEnd (start + 1);
          in
          {
            next = end;
            value = builtins.substring start (end - start) str;
            raw = isRaw;
          }
        else
          null;
      # Cargo's `cargo-platform` lexer treats every character inside `"..."` literally,
      # including backslashes, up to the next `"`.
      scanStr =
        start:
        let
          findEnd =
            i:
            if i >= len then
              null
            else if charAt i == "\"" then
              i
            else
              findEnd (i + 1);
          end = findEnd start;
        in
        if end == null then
          null
        else
          {
            next = end + 1;
            value = builtins.substring start (end - start) str;
          };
      go =
        i: acc:
        if i >= len then
          acc
        else
          let
            c = charAt i;
          in
          if isSpace c then
            go (i + 1) acc
          else if c == "(" || c == ")" || c == "," || c == "=" then
            go (i + 1) (
              acc
              ++ [
                {
                  type = "punct";
                  value = c;
                }
              ]
            )
          else if c == "\"" then
            let
              res = scanStr (i + 1);
            in
            if res == null then
              null
            else
              go res.next (
                acc
                ++ [
                  {
                    type = "string";
                    value = res.value;
                  }
                ]
              )
          else if isIdentStart c then
            let
              res = scanIdent i;
            in
            if res == null then
              null
            else
              go res.next (
                acc
                ++ [
                  {
                    type = "ident";
                    inherit (res) value raw;
                  }
                ]
              )
          else
            null;
    in
    go 0 [ ];

  parseCfgPred =
    tokens:
    if tokens == [ ] then
      { ok = false; }
    else
      let
        tok = builtins.head tokens;
        rest = builtins.tail tokens;
      in
      if tok.type != "ident" then
        { ok = false; }
      else if
        rest != [ ] && (builtins.head rest).type == "punct" && (builtins.head rest).value == "="
      then
        let
          rest1 = builtins.tail rest;
        in
        if rest1 != [ ] && (builtins.head rest1).type == "string" then
          {
            ok = true;
            node = {
              kind = "kv";
              key = tok.value;
              val = (builtins.head rest1).value;
            };
            rest = builtins.tail rest1;
          }
        else
          { ok = false; }
      else if
        !(tok.raw or false)
        && rest != [ ]
        && (builtins.head rest).type == "punct"
        && (builtins.head rest).value == "("
      then
        let
          parseArgs =
            toks: args:
            if toks == [ ] then
              { ok = false; }
            else if (builtins.head toks).type == "punct" && (builtins.head toks).value == ")" then
              {
                ok = true;
                inherit args;
                rest = builtins.tail toks;
              }
            else
              let
                p = parseCfgPred toks;
              in
              if !p.ok || p.rest == [ ] then
                { ok = false; }
              else if (builtins.head p.rest).type == "punct" && (builtins.head p.rest).value == "," then
                parseArgs (builtins.tail p.rest) (args ++ [ p.node ])
              else if (builtins.head p.rest).type == "punct" && (builtins.head p.rest).value == ")" then
                {
                  ok = true;
                  args = args ++ [ p.node ];
                  rest = builtins.tail p.rest;
                }
              else
                { ok = false; };
          parsedArgs = parseArgs (builtins.tail rest) [ ];
        in
        if !parsedArgs.ok then
          { ok = false; }
        else
          {
            ok = true;
            node = {
              kind = "call";
              name = tok.value;
              args = parsedArgs.args;
            };
            rest = parsedArgs.rest;
          }
      else
        {
          ok = true;
          node = {
            kind = "ident";
            name = tok.value;
          };
          inherit rest;
        };

  parseTargetSpec =
    rawSpec:
    let
      trimmed = lib.strings.trim rawSpec;
      isCfg =
        lib.hasPrefix "cfg" trimmed
        && lib.hasPrefix "(" (lib.strings.trim (lib.removePrefix "cfg" trimmed));
    in
    if !isCfg then
      {
        kind = "triple";
        triple = trimmed;
      }
    else
      let
        toks = tokenizeCfg trimmed;
      in
      if
        toks == null
        || builtins.length toks < 4
        ||
          (builtins.elemAt toks 0) != {
            type = "ident";
            value = "cfg";
            raw = false;
          }
        ||
          (builtins.elemAt toks 1) != {
            type = "punct";
            value = "(";
          }
      then
        { kind = "unknown"; }
      else
        let
          inner = parseCfgPred (lib.drop 2 toks);
        in
        if
          inner.ok
          && builtins.length inner.rest == 1
          &&
            (builtins.head inner.rest) == {
              type = "punct";
              value = ")";
            }
        then
          inner.node
        else
          { kind = "unknown"; };

  # Three-valued Kleene evaluator (`true`, `false`, or `null` for unknown) for a parsed
  # Cargo target predicate under `mode`: `"wasm32"` (`wasm32-unknown-unknown`) or `"host"`
  # (a non-wasm build host). Unknown predicates stay `null` through `not`/`all`/`any` and
  # evaluate conservatively to `true` in `matchesTargetCfg`.
  evalCfgNode =
    mode: node:
    if node.kind == "unknown" then
      null
    else if node.kind == "triple" then
      if mode == "wasm32" then
        node.triple == "wasm32-unknown-unknown"
      else if mode == "host" then
        if lib.hasPrefix "wasm32-" node.triple || lib.hasPrefix "wasm64-" node.triple then false else null
      else
        null
    else if node.kind == "ident" then
      if node.name == "true" then
        true
      else if node.name == "false" then
        false
      else if mode == "wasm32" then
        if node.name == "unix" || node.name == "windows" then false else null
      else
        null
    else if node.kind == "kv" then
      if mode == "wasm32" then
        if node.key == "target_arch" then
          node.val == "wasm32"
        else if node.key == "target_family" then
          node.val == "wasm"
        else if node.key == "target_os" then
          node.val == "unknown"
        else if node.key == "target_env" then
          node.val == ""
        else if node.key == "target_vendor" then
          node.val == "unknown"
        else if node.key == "target_pointer_width" then
          node.val == "32"
        else if node.key == "target_endian" then
          node.val == "little"
        else if node.key == "target_abi" then
          node.val == ""
        else
          null
      else if mode == "host" then
        if node.key == "target_arch" then
          if node.val == "wasm32" || node.val == "wasm64" then false else null
        else if node.key == "target_family" then
          if node.val == "wasm" then false else null
        else if node.key == "target_os" then
          if
            lib.elem node.val [
              "unknown"
              "wasi"
              "emscripten"
            ]
          then
            false
          else
            null
        else
          null
      else
        null
    else if node.kind == "call" then
      if node.name == "not" then
        if builtins.length node.args != 1 then
          null
        else
          let
            v = evalCfgNode mode (builtins.head node.args);
          in
          if v == null then null else !v
      else if node.name == "all" then
        let
          vals = map (evalCfgNode mode) node.args;
        in
        if lib.any (v: v == false) vals then
          false
        else if lib.any (v: v == null) vals then
          null
        else
          true
      else if node.name == "any" then
        let
          vals = map (evalCfgNode mode) node.args;
        in
        if lib.any (v: v == true) vals then
          true
        else if lib.any (v: v == null) vals then
          null
        else
          false
      else
        null
    else
      null;

  matchesTargetCfg =
    mode: cfgSpec:
    if mode == "any" || cfgSpec == null then
      true
    else
      (evalCfgNode mode (parseTargetSpec cfgSpec)) != false;

  # Resolve a single Cargo dependency entry to its local workspace crate directory (or null
  # for non-workspace dependencies), honoring `workspace = true`, `path`, `package`,
  # `optional`, edition-dependent `default-features` inheritance, and `features` on both
  # the crate and workspace entries.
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

        # For `workspace = true`, Cargo keeps workspace defaults active on editions < 2024
        # even when the member sets `default-features = false`; Edition 2024+ honors the
        # member override.
        edition = crateEditionOf crateName;
        wsDefaultFeatures = wsSpec.default-features or true;
        defaultFeatures =
          if !useWorkspace then
            spec.default-features or true
          else if edition >= 2024 then
            if spec ? default-features then spec.default-features else wsDefaultFeatures
          else
            wsDefaultFeatures || (spec.default-features or false);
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

  # Target-filtered dependency tables declared in `crates/<name>/Cargo.toml`:
  # `[dependencies]` and `[target.<cfg>.dependencies]` match `mode`;
  # `[build-dependencies]` and `[target.<cfg>.build-dependencies]` match `buildMode` (host);
  # and (when `includeDev` is true) top-level and target-specific `dev-dependencies` match `mode`.
  matchingDepTablesOf =
    {
      mode ? "any",
      buildMode ? "any",
      includeDev ? false,
    }:
    crateName:
    let
      manifest = crateManifests.${crateName};
      targetEntries = lib.mapAttrsToList (cfgSpec: tbl: {
        inherit cfgSpec tbl;
      }) (manifest.target or { });
      normalTables = [
        (manifest.dependencies or { })
      ]
      ++ map (e: e.tbl.dependencies or { }) (
        lib.filter (e: matchesTargetCfg mode e.cfgSpec) targetEntries
      );
      buildTables = [
        (manifest.build-dependencies or { })
      ]
      ++ map (e: e.tbl.build-dependencies or { }) (
        lib.filter (e: matchesTargetCfg buildMode e.cfgSpec) targetEntries
      );
      devTables = lib.optionals includeDev (
        [ (manifest.dev-dependencies or { }) ]
        ++ map (e: e.tbl.dev-dependencies or { }) (
          lib.filter (e: matchesTargetCfg mode e.cfgSpec) targetEntries
        )
      );
    in
    {
      inherit normalTables buildTables devTables;
    };

  # All optional dependency keys (workspace and external) active under `(mode, buildMode)`.
  optionalDepKeysOf =
    {
      mode ? "any",
      buildMode ? "any",
    }:
    crateName:
    let
      tables = matchingDepTablesOf { inherit mode buildMode; } crateName;
      optKeysInTable =
        table:
        lib.filter (k: builtins.isAttrs table.${k} && (table.${k}.optional or false)) (
          builtins.attrNames table
        );
    in
    sortUnique (lib.concatMap optKeysInTable (tables.normalTables ++ tables.buildTables));

  explicitDepRefsOf =
    crateName:
    let
      featuresTable = crateManifests.${crateName}.features or { };
    in
    sortUnique (
      lib.concatMap (items: map (lib.removePrefix "dep:") (lib.filter (lib.hasPrefix "dep:") items)) (
        builtins.attrValues featuresTable
      )
    );

  # Seed `"default"` whenever `"default"` is in the crate's effective feature set: either an
  # explicit `[features].default` entry or an implicit feature generated for an optional
  # dependency keyed `"default"` not suppressed by `dep:default`.
  defaultFeatOf =
    {
      mode ? "any",
      buildMode ? "any",
    }:
    crateName:
    let
      featuresTable = crateManifests.${crateName}.features or { };
      optKeys = optionalDepKeysOf { inherit mode buildMode; } crateName;
      explicitDepRefs = explicitDepRefsOf crateName;
      hasDefault =
        (featuresTable ? default) || (lib.elem "default" optKeys && !(lib.elem "default" explicitDepRefs));
    in
    lib.optional hasDefault "default";

  # Match Cargo's proc-macro target classification: an explicit `[lib].proc-macro`
  # (or legacy `proc_macro`) boolean takes precedence over `"proc-macro"` in
  # `[lib].crate-type` / `crate_type`.
  isProcMacro =
    crateName:
    let
      libTarget = crateManifests.${crateName}.lib or { };
      explicit = libTarget.proc-macro or libTarget.proc_macro or null;
    in
    if explicit != null then
      explicit
    else
      builtins.elem "proc-macro" (libTarget.crate-type or libTarget.crate_type or [ ]);

  # Local workspace crate dependencies declared in `crates/<name>/Cargo.toml` for the
  # active target and host modes.
  crateDepsOf =
    {
      mode ? "any",
      buildMode ? "any",
      includeDev ? false,
    }:
    crateName:
    let
      tables = matchingDepTablesOf { inherit mode buildMode includeDev; } crateName;
      extractTable =
        {
          isDev ? false,
          isBuild ? false,
        }:
        attrs:
        lib.filter (x: x != null) (
          lib.mapAttrsToList (
            depKey: spec:
            let
              resolved = resolveDepEntry crateName depKey spec;
            in
            if resolved == null then
              null
            else
              resolved
              // {
                optional = if isDev then false else resolved.optional;
                targetMode = if isBuild || isProcMacro resolved.target then buildMode else mode;
              }
          ) attrs
        );
    in
    lib.concatMap (extractTable { }) tables.normalTables
    ++ lib.concatMap (extractTable { isBuild = true; }) tables.buildTables
    ++ lib.concatMap (extractTable { isDev = true; }) tables.devTables;

  # Expand intra-crate `[features]` references (`dep:<key>`, `<key>/<feat>`, `<key>?/<feat>`,
  # and bare `<key>`) to a fixpoint for `crateName`. Strong forwarding `<key>/<feat>` only
  # activates a same-named feature when `<key>` is an optional dependency.
  expandCrateFeatures =
    {
      mode ? "any",
      buildMode ? "any",
    }:
    crateName: seedFeatures:
    let
      featuresTable = crateManifests.${crateName}.features or { };
      explicitDepRefs = explicitDepRefsOf crateName;
      optionalDepKeys = optionalDepKeysOf { inherit mode buildMode; } crateName;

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
                lib.optional (lib.elem depKey optionalDepKeys && featuresTable ? ${depKey}) depKey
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
  # (explicit and implicit default features, explicit dependency features, `dep:<key>`,
  # `<key>/<feat>`, `<key>?/<feat>`, and bare `<key>`) across workspace edges until a
  # fixpoint. When `targetProfile` is set (e.g. `"wasm32"`), target dependencies evaluate
  # predicates against `targetProfile` while build dependencies and proc-macros evaluate
  # against `"host"`.
  workspaceClosure =
    {
      roots,
      devRoots ? [ ],
      extraFeatures ? { },
      defaultFeatures ? true,
      includeAllOptional ? false,
      targetProfile ? null,
    }:
    let
      rootMode = if targetProfile == null then "any" else targetProfile;
      buildMode = if targetProfile == null then "any" else "host";
      stateKey = mode: crateName: "${mode}:${crateName}";

      initialState = builtins.listToAttrs (
        map (
          root:
          let
            mode = if isProcMacro root then buildMode else rootMode;
          in
          {
            name = stateKey mode root;
            value = {
              crate = root;
              inherit mode;
              features = sortUnique (
                lib.optionals defaultFeatures (defaultFeatOf { inherit mode buildMode; } root)
                ++ (extraFeatures.${root} or [ ])
              );
            };
          }
        ) (sortUnique roots)
      );

      mergeState =
        acc: mode: crateName: feats:
        let
          key = stateKey mode crateName;
          existing =
            acc.${key} or {
              crate = crateName;
              inherit mode;
              features = [ ];
            };
        in
        acc
        // {
          ${key} = existing // {
            features = sortUnique (existing.features ++ feats);
          };
        };

      stepState =
        state:
        builtins.foldl' (
          acc: key:
          let
            entry = state.${key};
            crateName = entry.crate;
            mode = entry.mode;
            expanded = expandCrateFeatures { inherit mode buildMode; } crateName entry.features;
            deps = crateDepsOf {
              inherit mode buildMode;
              includeDev = mode == rootMode && lib.elem crateName devRoots;
            } crateName;
            activeDeps = lib.filter (
              d: !d.optional || includeAllOptional || lib.elem d.key expanded.enabledOptKeys
            ) deps;
          in
          builtins.foldl' (
            acc': dep:
            let
              targetFeats =
                lib.optionals dep.defaultFeatures (
                  defaultFeatOf {
                    mode = dep.targetMode;
                    inherit buildMode;
                  } dep.target
                )
                ++ dep.features
                ++ (expanded.strongDepFeatures.${dep.key} or [ ])
                ++ (expanded.weakDepFeatures.${dep.key} or [ ]);
            in
            mergeState acc' dep.targetMode dep.target targetFeats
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
    sortUnique (
      lib.filter (c: lib.elem c workspaceCrateNames) (
        map (entry: entry.crate) (builtins.attrValues finalState)
      )
    );

  missingFromClosure =
    {
      crates,
      roots,
      devRoots ? [ ],
      extraFeatures ? { },
      defaultFeatures ? true,
      includeAllOptional ? false,
      targetProfile ? null,
    }:
    lib.filter (dep: !(lib.elem dep crates)) (workspaceClosure {
      inherit
        roots
        devRoots
        extraFeatures
        defaultFeatures
        includeAllOptional
        targetProfile
        ;
    });

  coreLayerCrates = foundationCrates ++ coreCrates;
  engineLayerCrates = coreLayerCrates ++ engineCrates;
  cliCrates = engineLayerCrates ++ serverCrates;

  missingCliRoots = lib.filter (c: !(lib.elem c serverCrates)) cliRoots;
  missingBindingRoots = lib.filter (c: !(lib.elem c excludedWorkspaceCrates)) bindingRoots;
  missingFoundation = missingFromClosure {
    crates = foundationCrates;
    roots = foundationCrates;
    includeAllOptional = true;
  };
  missingCore = missingFromClosure {
    crates = coreLayerCrates;
    roots = coreCrates;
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
  };
  missingFmtWasm = missingFromClosure {
    crates = fmtWasmCrates;
    roots = fmtWasmRoots;
    targetProfile = "wasm32";
  };

  desktopManifest = lib.importTOML ../desktop/src-tauri/Cargo.toml;
  desktopDepTables = [
    (desktopManifest.dependencies or { })
    (desktopManifest.build-dependencies or { })
  ]
  ++ lib.concatMap (t: [
    (t.dependencies or { })
    (t.build-dependencies or { })
  ]) (builtins.attrValues (desktopManifest.target or { }));
  desktopDepSpecs = lib.concatMap (
    table:
    lib.filter (x: x != null) (
      lib.mapAttrsToList (
        _depKey: spec:
        if builtins.isAttrs spec && (spec ? path) then
          let
            target = workspaceCrateFromPath (
              normalizeRelPath [
                "desktop"
                "src-tauri"
              ] spec.path
            );
          in
          if target == null then
            null
          else
            {
              inherit target;
              defaultFeatures = spec.default-features or true;
              features = spec.features or [ ];
            }
        else
          null
      ) table
    )
  ) desktopDepTables;
  desktopDepRoots = sortUnique (map (d: d.target) desktopDepSpecs);
  desktopExtraFeatures = builtins.foldl' (
    acc: dep:
    acc
    // {
      ${dep.target} = sortUnique (
        (acc.${dep.target} or [ ])
        ++ lib.optionals dep.defaultFeatures (defaultFeatOf { } dep.target)
        ++ dep.features
      );
    }
  ) { } desktopDepSpecs;
  missingDesktopDeps = missingFromClosure {
    crates = desktopDepCrates;
    roots = desktopDepRoots;
    defaultFeatures = false;
    extraFeatures = desktopExtraFeatures;
  };
  overlappingLayers = lib.unique (
    lib.intersectLists foundationCrates coreCrates
    ++ lib.intersectLists coreLayerCrates engineCrates
    ++ lib.intersectLists engineLayerCrates serverCrates
  );

  # Overlay the real files of `crates` (and optionally the vendored crates plus extra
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
      + lib.optionalString includeVendor (
        lib.concatMapStrings (name: ''
          rm -rf "$out/vendor/${name}/Cargo.toml" "$out/vendor/${name}/src"
          cp -r --no-preserve=mode "${real}/vendor/${name}/." "$out/vendor/${name}/"
        '') vendoredCrates
      )
      + lib.concatMapStrings overlayCrate crates
      + (extraCopyScript real);
    };

  # Dummy source for an excluded binding workspace. Places the binding's own Cargo.lock at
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
          ++ lib.optional (bindingCrate == "sparkles-ffi") (crateManifestFileset "sparkles-ffi/bindgen")
          ++ map crateManifestFileset bindingDepCrates
        );
      };
    in
    craneLib.mkDummySrc {
      src = depsSrc;
      extraDummyScript = ''
        chmod -R u+w "$out"
        cp --no-preserve=mode "${cargoLock}" "$out/crates/${bindingCrate}/Cargo.lock"
      ''
      + realVendorScript;
    };

  # Cargo validates explicit example targets even in path dependencies.
  # Reuse Crane's placeholders so example edits do not rebuild bindings.
  bindingExampleStubs = bindingExampleStubsAt "..";
  bindingExampleStubsAt = cratesDir: dummySrc: ''
    for examples in "${dummySrc}"/crates/*/examples; do
      if [ -d "$examples" ]; then
        crate=$(basename "$(dirname "$examples")")
        chmod u+w "${cratesDir}/$crate"
        cp -r --no-preserve=mode "$examples" "${cratesDir}/$crate/"
      fi
    done
  '';

  # Strict runtime source for an excluded binding workspace (`crates/sparkles-ffi`,
  # `crates/sparkles-node`, or `crates/sparkles-py`), containing only its `binding-deps`
  # crate closure, the vendored crates, root `Cargo.toml`, and the binding crate itself.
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

  # Dummy source for the standalone `desktop/src-tauri` workspace. Places
  # `desktop/src-tauri/Cargo.lock` so `buildDepsOnly` with
  # `sourceRoot = "source/desktop/src-tauri"` caches third-party crates while keeping
  # every workspace crate stubbed (and without depending on the web UI bundle).
  mkDesktopDummySrc =
    let
      depsSrc = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions (
          [
            ../Cargo.toml
            vendorManifestFileset
            ../desktop/src-tauri/Cargo.toml
            ../desktop/src-tauri/src/main.rs
          ]
          ++ map crateManifestFileset desktopDepCrates
        );
      };
    in
    craneLib.mkDummySrc {
      src = depsSrc;
      extraDummyScript = ''
        chmod -R u+w "$out"
        cp --no-preserve=mode "${../desktop/src-tauri/Cargo.lock}" "$out/desktop/src-tauri/Cargo.lock"
      ''
      + realVendorScript;
    };

  # Strict runtime source for `desktop/src-tauri`, containing only its transitive
  # workspace crate closure, the vendored crates, root `Cargo.toml`, and the Tauri
  # manifest, sources, configuration, and icons.
  mkDesktopSrc = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions (
      [
        ../Cargo.toml
        ../desktop/src-tauri/Cargo.toml
        ../desktop/src-tauri/Cargo.lock
        ../desktop/src-tauri/build.rs
        ../desktop/src-tauri/src
        ../desktop/src-tauri/icons
        ../desktop/src-tauri/tauri.conf.json
        ../desktop/src-tauri/tauri.linux.conf.json
        vendorSourceFileset
      ]
      ++ map crateRuntimeFileset desktopDepCrates
    );
  };
in
assert lib.assertMsg (overlappingLayers == [ ])
  "nix/sources.nix: crates listed in multiple CLI build layers: ${lib.concatStringsSep ", " overlappingLayers}";
assert lib.assertMsg (missingCliRoots == [ ])
  "nix/sources.nix: serverCrates is missing declared CLI build roots: ${lib.concatStringsSep ", " missingCliRoots}";
assert lib.assertMsg (missingBindingRoots == [ ])
  "nix/sources.nix: excludedWorkspaceCrates is missing declared binding roots: ${lib.concatStringsSep ", " missingBindingRoots}";
assert lib.assertMsg (missingFoundation == [ ])
  "nix/sources.nix: foundationCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingFoundation}";
assert lib.assertMsg (missingCore == [ ])
  "nix/sources.nix: core layer is missing workspace dependencies: ${lib.concatStringsSep ", " missingCore}";
assert lib.assertMsg (missingEngine == [ ])
  "nix/sources.nix: engine layer is missing workspace dependencies: ${lib.concatStringsSep ", " missingEngine}";
assert lib.assertMsg (missingServer == [ ])
  "nix/sources.nix: CLI layers are missing workspace dependencies: ${lib.concatStringsSep ", " missingServer}";
assert lib.assertMsg (missingUnitTest == [ ])
  "nix/sources.nix: unitTestCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingUnitTest}";
assert lib.assertMsg (missingBindingDeps == [ ])
  "nix/sources.nix: bindingDepCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingBindingDeps}";
assert lib.assertMsg (missingFmtWasm == [ ])
  "nix/sources.nix: fmtWasmCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingFmtWasm}";
assert lib.assertMsg (missingDesktopDeps == [ ])
  "nix/sources.nix: desktopDepCrates is missing workspace dependencies: ${lib.concatStringsSep ", " missingDesktopDeps}";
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
    coreLayerCrates
    engineLayerCrates
    cliCrates
    coreTestModules
    unitTestCrates
    bindingDepCrates
    fmtWasmCrates
    desktopDepCrates
    mkWorkspaceLayerSrc
    mkBindingDummySrc
    bindingExampleStubs
    bindingExampleStubsAt
    mkBindingSrc
    mkDesktopDummySrc
    mkDesktopSrc
    ;
}

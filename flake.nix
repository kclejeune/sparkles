{
  description = "Sparkles: high-performance RDF / SPARQL database (Jena/Fuseki compatible, QLever-style index)";

  # The binary cache that the Nix workflow pushes this flake's builds to
  # (.github/workflows/nix.yml). Nix asks before it uses these settings, or takes them
  # with `accept-flake-config = true`.
  nixConfig = {
    extra-substituters = [ "https://cache.kclj.io" ];
    extra-trusted-public-keys = [ "cache.kclj.io-1:StGAmbogIZLS5IAQD2IQCbbmIjv3Sq8rl/AVEw4Sy7s=" ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    flake-parts.url = "github:hercules-ci/flake-parts";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ self, flake-parts, ... }:
    let
      serverCache = packages: {
        inherit (packages)
          sparkles
          sparkles-cli
          sparkles-ui
          sparkles-fmt-wasm
          ;
        sparkles-deps = packages.sparkles-cli.deps3p;
        sparkles-deps-foundation = packages.sparkles-cli.depsFoundation;
        sparkles-deps-core = packages.sparkles-cli.depsCore;
        sparkles-deps-engine = packages.sparkles-cli.depsEngine;
        sparkles-fmt-wasm-deps = packages.sparkles-fmt-wasm.cargoArtifacts;
      };
    in
    flake-parts.lib.mkFlake { inherit inputs; } (
      { withSystem, ... }:
      {
        systems = [
          "x86_64-linux"
          "aarch64-linux"
          "x86_64-darwin"
          "aarch64-darwin"
        ];

        flake = {
          # `services.sparkles`; the package defaults to this flake's build for the host.
          nixosModules.default =
            { lib, pkgs, ... }:
            {
              imports = [ ./nix/module.nix ];
              services.sparkles.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.sparkles;
            };
          nixosModules.sparkles = self.nixosModules.default;

          # `programs.sparkles` for Home Manager: the client's config files and agent hooks.
          # `homeModules` is the name Home Manager's own flake-parts module uses.
          homeModules.default =
            { lib, pkgs, ... }:
            {
              imports = [ ./nix/home-module.nix ];
              programs.sparkles.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.sparkles;
            };
          homeModules.sparkles = self.homeModules.default;

          # Automatic Linux builds warm the release packages and both image closures.
          releaseCache = inputs.nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
            system:
            let
              packages = self.packages.${system};
            in
            serverCache packages // { inherit (packages) image image-ocr; }
          );

          # What the manual Nix workflow builds and pushes to the binary cache: the
          # packages with their dependency layers, every package the benchmark runners
          # resolve (the comparison engines and data generators of nix/benchmarks.nix and
          # the nixpkgs tools of nix/benchmark-tools.nix), the dev shell and the checks
          # that need neither a VM nor a browser. `nix-fast-build --flake
          # .#cacheable.<system>` builds one system's set.
          cacheable = inputs.nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] (
            system:
            withSystem system (
              { self', pkgs, ... }:
              let
                inherit (pkgs) lib;
                # Fluree's release binaries (Business Source License 1.1) are included
                # unmodified: the owner decided on 2026-10-19 that pushing them to this
                # cache is fine, since Sparkles neither modifies them nor offers them as a
                # service.
                benchmarks = import ./nix/benchmarks.nix { inherit pkgs; };
                # as `nixpkgs#<name>` with `--inputs-from .` resolves them
                tools = lib.genAttrs (import ./nix/benchmark-tools.nix) (
                  name: inputs.nixpkgs.legacyPackages.${system}.${name}
                );
              in
              serverCache self'.packages
              // {
                inherit (self'.packages)
                  sparkles-py
                  sparkles-ffi
                  sparkles-jena
                  sparkles-node-native
                  sparkles-node
                  ;
                sparkles-tests-deps = self'.packages.sparkles-cli.passthru.testsDeps;
                sparkles-ffi-deps = self'.packages.sparkles-ffi.passthru.cargoArtifacts;
                sparkles-node-native-deps = self'.packages.sparkles-node-native.passthru.cargoArtifacts;
                devShell = self'.devShells.default;
              }
              // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
                inherit (self'.packages) sparkles-desktop;
                sparkles-desktop-deps = self'.packages.sparkles-desktop.passthru.cargoArtifacts;
              }
              // lib.mapAttrs' (name: lib.nameValuePair "bench-${name}") benchmarks
              // lib.mapAttrs' (name: lib.nameValuePair "tool-${name}") tools
              // lib.mapAttrs' (name: lib.nameValuePair "check-${name}") (
                removeAttrs self'.checks [
                  "nixos-module"
                  "ui-e2e"
                ]
              )
            )
          );

          # Adds `sparkles`, `sparkles-cli`, `sparkles-ui`, `sparkles-fmt-wasm`,
          # `sparkles-desktop` (on Linux) and the `sparkles-model-snapshots` helper to a
          # package set.
          overlays.default =
            final: prev:
            let
              pkgs = final.extend inputs.rust-overlay.overlays.default;
              craneLib = (inputs.crane.mkLib pkgs).overrideToolchain (
                p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml
              );
              fmtWasm = final.callPackage ./nix/fmt-wasm.nix { inherit craneLib; };
              ui = final.callPackage ./nix/ui.nix { inherit fmtWasm; };
            in
            {
              sparkles-fmt-wasm = fmtWasm;
              sparkles-ui = ui;
              sparkles = final.callPackage ./nix/package.nix { inherit craneLib ui; };
              sparkles-model-snapshots = final.callPackage ./nix/model-snapshots.nix { };
              sparkles-cli = final.callPackage ./nix/package.nix {
                inherit craneLib;
                ui = null;
              };
            }
            // final.lib.optionalAttrs final.stdenv.hostPlatform.isLinux {
              sparkles-desktop = final.callPackage ./nix/desktop.nix { inherit craneLib ui; };
            };
        };

        perSystem =
          {
            system,
            pkgs,
            lib,
            self',
            ...
          }:
          let
            toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
            # the Rust packages (crane, which builds the dependencies as a layer of their own)
            craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
            # the Python bindings (maturin, through nixpkgs' hooks)
            rustPlatform = pkgs.makeRustPlatform {
              cargo = toolchain;
              rustc = toolchain;
            };
            # Chromium for the Playwright UI tests (the dev shell and the `ui-e2e` check)
            # the JVM and Node bindings (layered Crane for the native libraries)
            python = pkgs.callPackage ./nix/python.nix { inherit craneLib rustPlatform; };
            jvm = pkgs.callPackage ./nix/jvm.nix { inherit craneLib; };
            node = pkgs.callPackage ./nix/node.nix { inherit craneLib; };
            playwrightBrowsers = pkgs.playwright-driver.browsers.override {
              withFirefox = false;
              withWebkit = false;
              withFfmpeg = false;
            };
          in
          {
            _module.args.pkgs = import inputs.nixpkgs {
              inherit system;
              overlays = [ inputs.rust-overlay.overlays.default ];
              config.allowUnfreePredicate = pkg: lib.getName pkg == "fluree";
            };

            packages = {
              # the formatter for the browser (WebAssembly), built into the UI
              sparkles-fmt-wasm = pkgs.callPackage ./nix/fmt-wasm.nix { inherit craneLib; };
              # the web UI (static SvelteKit build)
              sparkles-ui = pkgs.callPackage ./nix/ui.nix { fmtWasm = self'.packages.sparkles-fmt-wasm; };
              # `sparkles` binary: CLI + server with the UI embedded
              sparkles = pkgs.callPackage ./nix/package.nix {
                inherit craneLib;
                ui = self'.packages.sparkles-ui;
              };
              # same binary without the UI build (no Node.js needed; /ui shows a placeholder)
              sparkles-cli = pkgs.callPackage ./nix/package.nix {
                inherit craneLib;
                ui = null;
              };
              # the standard features already include `pdf-ocr` and `embed-local`, so the OCR
              # image holds the same binary; PDFium and ONNX Runtime come from the image or
              # the host at run time
              sparkles-ocr = self'.packages.sparkles;
              # the Python bindings (crates/sparkles-py) for nixpkgs' python3
              sparkles-py = python.package;
              # the JVM bindings' native library (lib/) with its generated Kotlin (share/uniffi)
              sparkles-ffi = jvm.ffi;
              # the sparkles-jena jar (share/java) with the host's native library inside
              sparkles-jena = jvm.jar;
              # the Node-API addon and installable JavaScript package archives
              sparkles-node-native = node.native;
              sparkles-node = node.packages;
              default = self'.packages.sparkles;
            }
            // import ./nix/benchmarks.nix { inherit pkgs; }
            // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              # Tauri v2 desktop workbench (Linux; macOS uses the Homebrew cask or native bundle)
              sparkles-desktop = pkgs.callPackage ./nix/desktop.nix {
                inherit craneLib;
                ui = self'.packages.sparkles-ui;
              };
              # OCI images of the server (nix/image.nix): `nix build .#image && ./result | docker load`
              image = pkgs.callPackage ./nix/image.nix { sparkles = self'.packages.sparkles; };
              image-ocr = pkgs.callPackage ./nix/image.nix {
                sparkles = self'.packages.sparkles;
                ocr = true;
              };
            };

            # `modelSnapshots { manifests = [ ./model.sparkles-manifest.json ]; }` builds a
            # read-only model store for `--models-dir` from pinned snapshot manifests (F12)
            legacyPackages.modelSnapshots = pkgs.callPackage ./nix/model-snapshots.nix { };

            apps.default = {
              type = "app";
              program = lib.getExe self'.packages.sparkles;
            };

            devShells.default = pkgs.mkShell {
              # Chromium for the Playwright UI tests (`mise run ui:e2e`). @playwright/test in
              # ui/package.json is pinned to this nixpkgs' playwright-driver version so that the
              # browser revisions match. Elsewhere `mise run ui:e2e` downloads its own.
              env = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
                PLAYWRIGHT_BROWSERS_PATH = playwrightBrowsers;
                PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
              };
              packages = [
                (toolchain.override {
                  extensions = [
                    "rust-src"
                    "rust-analyzer"
                  ];
                })
                pkgs.nodejs_24
                pkgs.pnpm_10
                # the scripts, and the Python bindings' tests (`mise run py:test`)
                (pkgs.python3.withPackages (ps: [
                  ps.pytest
                  ps.mypy
                  ps.rdflib
                ]))
                pkgs.maturin
                # the JVM bindings (`mise run jvm:test`): a Java 17 toolchain and Gradle 9
                pkgs.jdk17
                pkgs.gradle_9
                # Keep the Playwright revision on the workspace pin. Only mise
                # needs newer nixpkgs for the minimum version in mise.toml.
                (import (builtins.fetchTarball {
                  url = "https://github.com/NixOS/nixpkgs/archive/f13cc2263db2091fb4650f8029eb334455cbde33.tar.gz";
                  sha256 = "sha256-MUOpxIfAgUwK21CCfOOVW5fUuVQZp0NF0aIqd5iCPYA=";
                }) { inherit system; }).mise
              ];
            };

            checks = {
              inherit (self'.packages) sparkles sparkles-cli;
              # the engine's unit tests, on the packages' dependency layer
              sparkles-tests = self'.packages.sparkles-cli.passthru.tests;
              # rustfmt, including the language-binding crates' separate workspaces.
              fmt = craneLib.cargoFmt {
                pname = "sparkles";
                version = (lib.importTOML ./Cargo.toml).workspace.package.version;
                src = lib.fileset.toSource {
                  root = ./.;
                  fileset = lib.fileset.unions [
                    ./Cargo.toml
                    ./Cargo.lock
                    (craneLib.fileset.commonCargoSources ./crates)
                    (craneLib.fileset.commonCargoSources ./vendor)
                  ];
                };
                cargoExtraArgs = "--all";
                postBuild = ''
                  cargo fmt --manifest-path crates/sparkles-py/Cargo.toml -- --check
                  cargo fmt --manifest-path crates/sparkles-ffi/Cargo.toml -p sparkles-ffi -p sparkles-ffi-bindgen -- --check
                  cargo fmt --manifest-path crates/sparkles-node/Cargo.toml -- --check
                '';
              };
              python-bindings = python.check;
              node-bindings = node.check;
              # THIRD_PARTY_LICENSES-UI.md is the notices file the UI build writes (the build
              # itself fails on a non-permissive license)
              ui-licenses = pkgs.runCommand "sparkles-ui-licenses" { } ''
                if ! cmp -s ${self'.packages.sparkles-ui}/licenses.txt ${./THIRD_PARTY_LICENSES-UI.md}; then
                  echo "THIRD_PARTY_LICENSES-UI.md is out of date: run 'mise run licenses'" >&2
                  exit 1
                fi
                touch $out
              '';
            }
            // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              # Jena's own HTTP clients against the server (`mise run test:jena-clients`)
              jena-clients =
                let
                  src = lib.fileset.toSource {
                    root = ./.;
                    fileset = lib.fileset.unions [
                      ./scripts/sparkles-test-server.sh
                      ./scripts/test-jena-clients.sh
                      ./testsuite/jena-clients
                    ];
                  };
                in
                pkgs.runCommand "sparkles-jena-clients"
                  {
                    nativeBuildInputs = [
                      pkgs.bash
                      pkgs.curl
                    ];
                  }
                  ''
                    export HOME="$TMPDIR"
                    SPARKLES_BIN=${lib.getExe self'.packages.sparkles-cli} \
                    JENA_HOME=${pkgs.apache-jena} \
                    JAVA=${pkgs.jdk}/bin/java \
                      bash ${src}/scripts/test-jena-clients.sh
                    touch $out
                  '';
              nixos-module = pkgs.testers.runNixOSTest (import ./nix/test.nix { inherit self; });
              # the module without a VM; the settings check of the build needs the CLI
              nixos-settings = import ./nix/settings-test.nix {
                inherit pkgs;
                sparkles = self'.packages.sparkles-cli;
              };
              # the Home Manager module's files, read back by the CLI
              home-module = import ./nix/home-module-test.nix {
                inherit pkgs;
                sparkles = self'.packages.sparkles-cli;
              };
              nixos-models = import ./nix/models-test.nix {
                inherit pkgs;
                sparkles = self'.packages.sparkles-cli;
              };
              # the jar built offline, with Jena's contract tests, the binding's own tests and
              # the Java sample's tests as its check phase
              jvm-bindings = jvm.check;
              # the Playwright UI tests against the release binary, in nixpkgs' Chromium
              ui-e2e = pkgs.callPackage ./nix/ui-e2e.nix {
                inherit (self'.packages) sparkles;
                ui = self'.packages.sparkles-ui;
                browsers = playwrightBrowsers;
              };
            };

            formatter = pkgs.nixfmt;
          };
      }
    );
}

# Static SvelteKit build of the web UI (served by the server under /ui/). With `fmtWasm`
# (nix/fmt-wasm.nix) it formats in the browser; without, through POST /api/v1/tools/format.
{
  lib,
  stdenvNoCC,
  nodejs_24,
  pnpm_10,
  fetchPnpmDeps,
  pnpmConfigHook,
  fmtWasm ? null,
}:
stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "sparkles-ui";
  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  src = lib.fileset.toSource {
    root = ../ui;
    fileset = lib.fileset.difference ../ui (
      lib.fileset.unions [
        (lib.fileset.maybeMissing ../ui/node_modules)
        (lib.fileset.maybeMissing ../ui/build)
        (lib.fileset.maybeMissing ../ui/.svelte-kit)
        # a local `mise run ui:wasm` build (`fmtWasm` is this package's)
        (lib.fileset.maybeMissing ../ui/src/lib/wasm)
        # documentation edits do not rebuild the UI (and the server that embeds it)
        (lib.fileset.maybeMissing ../ui/README.md)
        # Vitest files live in src and scripts. Each Playwright suite has a config.
        (lib.fileset.fileFilter (
          file:
          lib.hasSuffix ".test.ts" file.name
          || (lib.hasPrefix "playwright." file.name && lib.hasSuffix ".config.ts" file.name)
        ) ../ui)
        (lib.fileset.maybeMissing ../ui/tests)
        (lib.fileset.maybeMissing ../ui/test-results)
        (lib.fileset.maybeMissing ../ui/playwright-report)
      ]
    );
  };

  nativeBuildInputs = [
    nodejs_24
    pnpm_10
    pnpmConfigHook
  ];

  pnpmDeps = fetchPnpmDeps {
    inherit (finalAttrs) pname version src;
    pnpm = pnpm_10;
    fetcherVersion = 4;
    hash = "sha256-U9x7rHNq5idfdWGTdzcr6Na9xa8SpWP8W6eil3kxkxQ=";
  };

  preBuild = lib.optionalString (fmtWasm != null) ''
    mkdir -p src/lib/wasm
    cp ${fmtWasm}/* src/lib/wasm/
  '';

  buildPhase = ''
    runHook preBuild
    pnpm build
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    cp -r build $out
    runHook postInstall
  '';

  meta = {
    description = "Web UI for the Sparkles RDF database";
    license = lib.licenses.asl20;
  };
})

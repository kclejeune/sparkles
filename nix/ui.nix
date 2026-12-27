# Static SvelteKit build of the web UI (served by the server under /ui/). With `fmtWasm`
# (nix/fmt-wasm.nix) it formats in the browser; without, through POST /$/format.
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
        ../ui/README.md
        # Vitest files live beside production modules but are never imported by the UI.
        (lib.fileset.fileFilter (file: lib.hasSuffix ".test.ts" file.name) ../ui/src)
        # the Playwright tests and their output are not part of the build
        (lib.fileset.maybeMissing ../ui/tests)
        (lib.fileset.maybeMissing ../ui/playwright.config.ts)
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
    hash = "sha256-hNEjonpIVdduhzHtIWtl6DRrny5Ca3HviIv1mrYGc9c=";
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

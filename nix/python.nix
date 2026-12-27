# Build the abi3 wheel once. The installed-package check has a separate source
# tree so changes to tests, parity data and fixtures only rebuild the check.
{
  lib,
  cacert,
  craneLib,
  runCommand,
  python3,
  rustPlatform,
}:
let
  crate = (lib.importTOML ../crates/sparkles-py/Cargo.toml).package;
  sources = import ./sources.nix { inherit lib craneLib; };
  binding = {
    bindingCrate = "sparkles-py";
    cargoLock = ../crates/sparkles-py/Cargo.lock;
  };
  package = python3.pkgs.buildPythonPackage {
    pname = "sparkles-rdf";
    inherit (crate) version;
    pyproject = true;

    src = sources.mkBindingSrc (
      binding
      // {
        extraFilesets = [
          ../LICENSE
          ../crates/sparkles-py/LICENSE
          ../crates/sparkles-py/pyproject.toml
          ../crates/sparkles-py/THIRD_PARTY_LICENSES.md
          ../crates/sparkles-py/python
        ];
      }
    );
    postPatch = sources.bindingExampleStubsAt "crates" (sources.mkBindingDummySrc binding);

    buildAndTestSubdir = "crates/sparkles-py";
    cargoRoot = "crates/sparkles-py";
    cargoDeps = rustPlatform.importCargoLock { lockFile = ../crates/sparkles-py/Cargo.lock; };

    nativeBuildInputs = [
      rustPlatform.cargoSetupHook
      rustPlatform.maturinBuildHook
    ];

    doCheck = false;
    pythonImportsCheck = [ "sparkles" ];

    meta = {
      description = "Python bindings for the Sparkles RDF/SPARQL database";
      homepage = "https://github.com/kclejeune/sparkles";
      license = lib.licenses.asl20;
      platforms = lib.platforms.unix;
    };
  };

  testSrc = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../crates/sparkles/bindings.toml
      ../crates/sparkles-core/tests/patch
      ../crates/sparkles-py/generate_http.py
      ../crates/sparkles-py/python
      ../crates/sparkles-py/tests
      ../docs/openapi.json
      ../testsuite/consolidation/results.json
      ../testsuite/formats
      ../testsuite/memory/demo21-core.json
    ];
  };
  testPython = python3.withPackages (ps: [
    package
    ps.pytest
    ps.mypy
    ps.rdflib
  ]);
in
{
  inherit package;
  check = runCommand "sparkles-python-installed-check" { } ''
    export HOME="$TMPDIR"
    export SSL_CERT_FILE=${cacert}/etc/ssl/certs/ca-bundle.crt
    cp -r --no-preserve=mode ${testSrc}/. .
    ${testPython}/bin/python -m pytest crates/sparkles-py/tests
    touch "$out"
  '';
}

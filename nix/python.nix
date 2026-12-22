# The Python bindings (crates/sparkles-py): the `sparkles` package, built into an abi3
# wheel by maturin from the crate's own Cargo.lock and installed for nixpkgs' Python. The
# check phase runs the pytest suite, with mypy's stubtest and the rdflib tests, on the
# installed package (`checks.python-bindings`).
#
# Its fileset includes only the binding's transitive `binding-deps` crate closure,
# the vendored crates, `crates/sparkles/bindings.toml` (read by `test_parity.py`), and
# `crates/sparkles-py`, so edits to `sparkles-server`, other bindings, docs, or unrelated
# tests never invalidate the wheel build.
{
  lib,
  cacert,
  python3,
  rustPlatform,
}:
let
  crate = (lib.importTOML ../crates/sparkles-py/Cargo.toml).package;
  sources = import ./sources.nix { inherit lib; };
in
python3.pkgs.buildPythonPackage {
  pname = "sparkles-rdf";
  inherit (crate) version;
  pyproject = true;

  src = sources.mkBindingSrc {
    bindingCrate = "sparkles-py";
    cargoLock = ../crates/sparkles-py/Cargo.lock;
    extraFilesets = [
      ../LICENSE
      ../crates/sparkles/bindings.toml
      ../testsuite/memory/demo21-core.json
      ../crates/sparkles-py/LICENSE
      ../crates/sparkles-py/pyproject.toml
      ../crates/sparkles-py/THIRD_PARTY_LICENSES.md
      ../crates/sparkles-py/python
      ../crates/sparkles-py/tests
    ];
  };

  buildAndTestSubdir = "crates/sparkles-py";
  cargoRoot = "crates/sparkles-py";
  cargoDeps = rustPlatform.importCargoLock { lockFile = ../crates/sparkles-py/Cargo.lock; };

  nativeBuildInputs = [
    rustPlatform.cargoSetupHook
    rustPlatform.maturinBuildHook
  ];

  nativeCheckInputs = [
    python3.pkgs.pytestCheckHook
    python3.pkgs.mypy
    python3.pkgs.rdflib
  ];
  enabledTestPaths = [ "crates/sparkles-py/tests" ];
  # the sandbox points SSL_CERT_FILE at a file that does not exist, and the HTTP client
  # (rustls with the platform's roots) cannot be built then, even for plain http: give
  # the tests the CA bundle a normal system has
  preCheck = ''
    export SSL_CERT_FILE=${cacert}/etc/ssl/certs/ca-bundle.crt
  '';
  pythonImportsCheck = [ "sparkles" ];

  meta = {
    description = "Python bindings for the Sparkles RDF/SPARQL database";
    homepage = "https://github.com/kclejeune/sparkles";
    license = lib.licenses.asl20;
    platforms = lib.platforms.unix;
  };
}

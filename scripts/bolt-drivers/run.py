#!/usr/bin/env python3
"""Run the official drivers against the Bolt listener (spec F29 §12).

Each driver runs client.* over bolt:// and neo4j:// against a plain server, and over
bolt+s:// and neo4j+s:// against one with TLS. The drivers are downloaded at the pinned
versions into .artifacts/bolt-drivers.
"""
import argparse
import hashlib
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent
CERTS = ROOT / "crates/sparkles-tls/testdata"
MAVEN = "https://repo1.maven.org/maven2/"

# The version of a driver and the version of Bolt that it agrees on with the server.
PYTHON = [("5.21.0", "5.4"), ("5.23.1", "5.6"), ("5.28.5", "5.8"), ("6.4.1", "5.8")]
JAVASCRIPT = [("5.28.3", "5.8")]
GO = [("v5.28.7", "5.8")]
# The bundled jar of 5.28.16 lacks one of its own classes and cannot connect.
JAVA = [("5.28.15", "5.8")]
# The files of the Java driver with their SHA-256 digests.
JARS = [
    ("org/neo4j/driver/neo4j-java-driver-all/5.28.15/neo4j-java-driver-all-5.28.15.jar",
     "63792902bc329a8f958a6117a48b573f8c2801ec629e5721f494d543d0ee2e21"),
    ("org/reactivestreams/reactive-streams/1.0.4/reactive-streams-1.0.4.jar",
     "f75ca597789b3dac58f61857b9ac2e1034a68fa672db35055a8fb4509e325f28"),
]


def sh(*args, cwd=None, env=None):
    subprocess.run([str(a) for a in args], cwd=cwd, env={**os.environ, **(env or {})}, check=True)


def python(store, version):
    venv = store / f"python-{version}"
    exe = venv / "bin/python"
    if not (venv / "ready").exists():
        shutil.rmtree(venv, ignore_errors=True)
        sh(sys.executable, "-m", "venv", venv)
        sh(exe, "-m", "pip", "install", "-q", "--disable-pip-version-check", "--only-binary", ":all:",
           "--no-deps", f"neo4j=={version}", "pytz==2025.2")
        (venv / "ready").touch()
    return [exe, "-W", "ignore", HERE / "client.py"], {"SSL_CERT_FILE": CERTS / "ca.pem"}


def javascript(store, version):
    home = store / f"javascript-{version}"
    home.mkdir(parents=True, exist_ok=True)
    (home / "package.json").write_text('{"private": true}\n')
    if not (home / "ready").exists():
        sh("npm", "install", "--ignore-scripts", "--no-audit", "--no-fund", "--silent",
           f"neo4j-driver@{version}", cwd=home)
        (home / "ready").touch()
    shutil.copy(HERE / "client.mjs", home)
    return ["node", home / "client.mjs"], {"NODE_EXTRA_CA_CERTS": CERTS / "ca.pem"}


def go(store, version):
    home = store / f"go-{version}"
    home.mkdir(parents=True, exist_ok=True)
    shutil.copy(HERE / "client.go", home / "main.go")
    if not (home / "go.mod").exists():
        sh("go", "mod", "init", "client", cwd=home)
    sh("go", "get", f"github.com/neo4j/neo4j-go-driver/v5@{version}", cwd=home)
    sh("go", "build", "-o", "client", ".", cwd=home, env={"CGO_ENABLED": "0"})
    return [home / "client"], {"SSL_CERT_FILE": CERTS / "ca.pem"}


def java(store, version):
    home = store / f"java-{version}"
    home.mkdir(parents=True, exist_ok=True)
    jars = []
    for path, digest in JARS:
        jar = home / path.rsplit("/", 1)[1]
        if not jar.exists():
            with urllib.request.urlopen(MAVEN + path) as r:
                jar.write_bytes(r.read())
        if hashlib.sha256(jar.read_bytes()).hexdigest() != digest:
            jar.unlink()
            sys.exit(f"{path} does not have its pinned digest")
        jars.append(str(jar))
    trust = home / "trust.p12"
    trust.unlink(missing_ok=True)
    sh("keytool", "-importcert", "-noprompt", "-alias", "ca", "-file", CERTS / "ca.pem",
       "-keystore", trust, "-storetype", "PKCS12", "-storepass", "changeit")
    return ["java", f"-Djavax.net.ssl.trustStore={trust}", "-Djavax.net.ssl.trustStorePassword=changeit",
            "-cp", os.pathsep.join(jars), HERE / "Client.java"], {}


DRIVERS = {
    "python": (python, PYTHON), "javascript": (javascript, JAVASCRIPT),
    "go": (go, GO), "java": (java, JAVA),
}


class Server:
    """A server with the dataset `t` and the user `reader`."""

    def __init__(self, binary, home, tls):
        self.log = home / "server.log"
        config = home / "auth.toml"
        hashed = subprocess.run([binary, "auth", "hash"], input="reader-pw\n", text=True,
                                capture_output=True, check=True).stdout.strip()
        config.write_text(f'version = 1\n[[users]]\nname = "reader"\npassword = "{hashed}"\n'
                          'datasets = { t = "read" }\n')
        config.chmod(0o600)
        data = home / "data"
        sh(binary, "load", "--create", "--loc", home / "t", HERE / "data.ttl")
        args = [binary, "serve", "--host", "127.0.0.1", "--port", "0", "--data", data,
                "--loc", f"t={home / 't'}", "--auth-config", config,
                "--bolt-bind", "127.0.0.1:0", "--bolt-default-dataset", "t"]
        if tls:
            args += ["--tls-cert", CERTS / "server.pem", "--tls-key", CERTS / "server-key.pem"]
        with self.log.open("w") as log:
            self.process = subprocess.Popen([str(a) for a in args], stdout=log, stderr=log,
                                            env={**os.environ, "NO_COLOR": "1", "RUST_LOG": "sparkles=info"})
        self.address = self.wait()

    def wait(self):
        for _ in range(600):
            text = self.log.read_text()
            found = re.search(r"Bolt at bolt(?:\+s)?://(\S+)", text)
            if found and "listening on" in text:
                return found[1].replace("127.0.0.1", "localhost")
            if self.process.poll() is not None:
                break
            time.sleep(0.1)
        self.stop()
        sys.exit(f"the server did not start:\n{self.log.read_text()}")

    def stop(self):
        self.process.terminate()
        self.process.wait(30)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=pathlib.Path, help="the sparkles binary")
    parser.add_argument("drivers", nargs="*", metavar="driver", help=f"any of {', '.join(DRIVERS)} (default: all)")
    args = parser.parse_args()
    if unknown := set(args.drivers) - set(DRIVERS):
        parser.error(f"no driver {', '.join(sorted(unknown))}")
    store = ROOT / ".artifacts/bolt-drivers"
    store.mkdir(parents=True, exist_ok=True)
    clients = []
    for name in args.drivers or DRIVERS:
        prepare, versions = DRIVERS[name]
        clients += [(f"{name} {v}", bolt, prepare(store, v)) for v, bolt in versions]
    failed = 0
    for tls in (False, True):
        with tempfile.TemporaryDirectory() as home:
            server = Server(args.binary.resolve(), pathlib.Path(home), tls)
            try:
                for name, bolt, (command, env) in clients:
                    for scheme in ("bolt+s", "neo4j+s") if tls else ("bolt", "neo4j"):
                        run = subprocess.run(
                            [*map(str, command), f"{scheme}://{server.address}", bolt],
                            env={**os.environ, **{k: str(v) for k, v in env.items()}},
                            capture_output=True, text=True, timeout=300)
                        ok = run.returncode == 0
                        failed += not ok
                        print(f"{'ok    ' if ok else 'FAILED'} {name}, Bolt {bolt}, {scheme}", flush=True)
                        if not ok:
                            print((run.stdout + run.stderr)[-3000:])
            finally:
                server.stop()
                if failed:
                    print(server.log.read_text()[-3000:])
    if failed:
        sys.exit(f"{failed} runs failed")


if __name__ == "__main__":
    main()

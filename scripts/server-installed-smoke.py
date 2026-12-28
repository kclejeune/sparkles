"""Test an extracted candidate on a native runner or in a clean container; never build."""
import argparse
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("server_artifact", Path(__file__).with_name("server-artifact.py"))
artifact = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(artifact)
PREDICATE = "urn:sparkles:smoke:value"
XSD = "http://www.w3.org/2001/XMLSchema#integer"
SELECT = f"SELECT ?s ?value WHERE {{ ?s <{PREDICATE}> ?value }} ORDER BY ?s"


def expected_bindings(extra=False):
    values = [(f"urn:sparkles:smoke:{i:02}", str(i)) for i in range(10)]
    if extra:
        values.append(("urn:sparkles:smoke:extra", "10"))
    return [{"s": {"type": "uri", "value": subject},
             "value": {"type": "literal", "value": value, "datatype": XSD}}
            for subject, value in values]


class Queries:
    def request(self, path, data=None, content_type=None):
        headers = {"Accept": "application/sparql-results+json"}
        if content_type:
            headers["Content-Type"] = content_type
        request = urllib.request.Request(self.base + path, data=data, headers=headers)
        with urllib.request.urlopen(request, timeout=10) as response:
            artifact.require(200 <= response.status < 300, "unexpected HTTP status")
            return response.read(), response.headers.get_content_type()

    def query(self, dataset, query):
        body = urllib.parse.urlencode({"query": query}).encode()
        result, _ = self.request(f"/{dataset}/sparql", body, "application/x-www-form-urlencoded")
        return json.loads(result)

    def answers(self, dataset, extra=False):
        artifact.require(self.query(dataset, SELECT)["results"]["bindings"] == expected_bindings(extra),
                         f"{dataset}: wrong ordered SELECT bindings")
        present = f'ASK {{ <urn:sparkles:smoke:00> <{PREDICATE}> "0"^^<{XSD}> }}'
        absent = f'ASK {{ <urn:sparkles:smoke:missing> <{PREDICATE}> ?o }}'
        artifact.require(self.query(dataset, present).get("boolean") is True, "present ASK is not true")
        artifact.require(self.query(dataset, absent).get("boolean") is False, "absent ASK is not false")
        count = self.query(dataset, "SELECT (COUNT(*) AS ?count) WHERE { ?s ?p ?o }")
        artifact.require(count["results"]["bindings"][0]["count"]["value"] == str(11 if extra else 10),
                         "wrong dataset count")


class Runtime(Queries):
    def __init__(self, image, root, data, logs, execute=None, user=None, arch="amd64"):
        self.image, self.root, self.data, self.logs = image, root, data, logs
        self.execute = execute or subprocess.run
        self.user = user if user is not None else (os.getuid(), os.getgid())
        self.name = "sparkles-installed-" + uuid.uuid4().hex
        self.arch = arch
        self.created = False
        self.base = None

    def docker(self, *args, check=True, timeout=45):
        result = self.execute(["docker", *map(str, args)], capture_output=True, text=True,
                              timeout=timeout)
        if check and result.returncode:
            raise RuntimeError(f"docker {args[0]} failed: {result.stderr.strip()}")
        return result

    def binary(self, *args):
        return self.docker("exec", self.name, "/opt/sparkles/bin/sparkles", *args).stdout

    def start(self):
        # No image is built and no runtime packages or libraries are installed.
        artifact.require(all(value > 0 for value in self.user),
                         "installed smoke requires a non-root host UID and GID")
        # Exercise all three OTLP HTTP exporters on the minimal images without
        # configuring private CA paths or sending telemetry outside the container.
        minimal = self.image in (artifact.IMAGES["runtimes"]["debian11"], artifact.IMAGES["runtimes"]["alpine"])
        trust = (["--tmpfs", "/etc/ssl:ro,nosuid,nodev",
                  "--env", "OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:1",
                  "--env", "OTEL_EXPORTER_OTLP_TIMEOUT=100"] if minimal else [])
        # Even a timed-out create may leave the uniquely named container behind.
        self.created = True
        self.docker("create", "--name", self.name, "--pull=never", f"--platform=linux/{self.arch}",
                    "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
                    "--memory=1g", "--memory-swap=1g", "--pids-limit=256", "--cpus=1",
                    "--user", f"{self.user[0]}:{self.user[1]}",
                    "--tmpfs", "/tmp:rw,nosuid,nodev,mode=1777",
                    "--mount", f"type=bind,source={self.root},target=/opt/sparkles,readonly",
                    "--mount", f"type=bind,source={self.data},target=/data",
                    "--env", "XDG_CONFIG_HOME=/tmp/config", "--env", "XDG_CACHE_HOME=/tmp/cache",
                    "--env", "XDG_STATE_HOME=/tmp/state", "--env", "SPARKLES_UI_DIR=",
                    "--env", "LD_LIBRARY_PATH=", "--publish", "127.0.0.1::3030",
                    *trust,
                    "--entrypoint", "/opt/sparkles/bin/sparkles", self.image,
                    "--memory-profile", "small", "serve", "--data-dir", "/data",
                    "--host", "0.0.0.0", "--port", "3030", "--allow-open-network",
                    *(["--otel", "--otel-logs"] if minimal else []))
        self.docker("start", self.name)
        address = self.docker("port", self.name, "3030/tcp").stdout.strip()
        artifact.require(address.startswith("127.0.0.1:") and address.count("\n") == 0,
                         "runtime must publish only one loopback port")
        self.base = "http://" + address
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            try:
                self.request("/api/v1/server/ready")
                self.binary("server", "ready", "--quiet", "--timeout", "4", "--server", "127.0.0.1:3030")
                return
            except (urllib.error.URLError, TimeoutError, ConnectionError):
                state = self.docker("inspect", "--format={{.State.Running}}", self.name).stdout.strip()
                artifact.require(state == "true", "installed server exited during startup")
                time.sleep(0.2)
        raise RuntimeError("installed server did not become ready within 120 seconds")

    def stop(self):
        self.docker("stop", "--time", "30", self.name, timeout=40)
        state = json.loads(self.docker("inspect", "--format={{json .State}}", self.name).stdout)
        artifact.require(state["ExitCode"] == 0 and not state.get("OOMKilled"),
                         f"server did not exit gracefully: {state}")

    def cleanup(self):
        if self.created:
            try:
                result = self.docker("logs", self.name, check=False)
                self.logs.write_text(result.stdout + result.stderr)
            finally:
                removal = self.docker("rm", "--force", self.name, check=False)
                self.created = removal.returncode != 0 and "No such container" not in removal.stderr
                artifact.require(not self.created, "failed to remove installed-smoke container")


def exercise(process, generation):
    if generation == 0:
        triples = "".join(f'<urn:sparkles:smoke:{i:02}> <{PREDICATE}> "{i}"^^<{XSD}> .\n'
                          for i in range(10)).encode()
        for dataset, kind in (("ephemeral", "mem"), ("durable", "persistent")):
            process.request("/api/v1/datasets", json.dumps({"dbName": dataset, "dbType": kind}).encode(),
                            "application/json")
            process.request(f"/{dataset}/data", triples, "application/n-triples")
            process.answers(dataset)
        update = f'INSERT DATA {{ <urn:sparkles:smoke:extra> <{PREDICATE}> "10"^^<{XSD}> }}'
        process.request("/durable/update", update.encode(), "application/sparql-update")
        process.answers("durable", extra=True)
    else:
        process.answers("durable", extra=True)
        try:
            result = process.query("ephemeral", "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }")
            artifact.require(result["results"]["bindings"][0]["n"]["value"] == "0",
                             "memory dataset unexpectedly persisted data")
        except urllib.error.HTTPError as error:
            artifact.require(error.code == 404, "unexpected memory dataset reopen response")


class Native(Queries):
    """Exercise the installed executable outside the source tree on Windows and macOS."""

    def __init__(self, binary, data, logs):
        self.exe, self.data, self.logs = binary, data, logs
        self.env = dict(os.environ, RUST_LOG="info", NO_COLOR="1", SPARKLES_UI_DIR="")
        self.child = None

    def binary(self, *args):
        return subprocess.run([self.exe, *args], cwd=self.data, env=self.env,
                              check=True, capture_output=True, timeout=45, text=True).stdout

    def start(self):
        with self.logs.open("wb") as log:
            self.child = subprocess.Popen([self.exe, "--memory-profile", "small", "serve", "--data-dir",
                                           self.data, "--host", "127.0.0.1", "--port", "0"],
                                          cwd=self.data, env=self.env, stdout=log, stderr=log)
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline and self.child.poll() is None:
            match = re.search(rb"listening on http://127[.]0[.]0[.]1:([0-9]+)/", self.logs.read_bytes())
            if match:
                self.base = f"http://127.0.0.1:{int(match[1])}"
                try:
                    self.request("/api/v1/server/ready")
                    self.binary("server", "ready", "--server", self.base)
                    return
                except (urllib.error.URLError, TimeoutError, ConnectionError):
                    pass
            time.sleep(0.2)
        raise RuntimeError(self.logs.read_text(errors="replace"))

    def stop(self):
        artifact.require(self.child.poll() is None, "installed server exited before shutdown")
        self.child.terminate()
        result = self.child.wait(timeout=40)
        # TerminateProcess on Windows is an abrupt stop. The second open checks WAL recovery.
        artifact.require(os.name == "nt" or result == 0, "installed server failed shutdown")

    def cleanup(self):
        if self.child and self.child.poll() is None:
            self.child.kill()
            self.child.wait()


def smoke(archive, checksums, version, runtime, output, target=artifact.TARGET):
    artifact.require(runtime == "native" or runtime in artifact.IMAGES["runtimes"], "unsupported runtime image")
    output = Path(output).resolve()
    output.mkdir(parents=True, exist_ok=False)
    native = runtime == "native"
    image = None if native else artifact.IMAGES["runtimes"][runtime]
    user = (None, None) if native else (os.getuid(), os.getgid())
    receipt = {"passed": False, "runtime": runtime, "image": image,
               "container_user": {"uid": user[0], "gid": user[1]},
               "archive_sha256": artifact.sha256(archive), "version": version}
    try:
        artifact.require(native or all(value > 0 for value in user),
                         "installed smoke requires a non-root host UID and GID")
        with tempfile.TemporaryDirectory(prefix="sparkles-installed-") as temporary:
            work = Path(temporary)
            root, record = artifact.verify(archive, checksums, work / "installed", version, target)
            artifact.require(record.get("builder") == artifact.BUILDERS[target], "wrong builder identity")
            artifact.require(record.get("default_features_requested") is True, "defaults were not requested")
            receipt["commit"] = record["commit"]
            # The pinned runtime must already exist locally; pulling is a separate explicit step.
            data = work / "data"
            data.mkdir()
            for generation in range(2):
                logs = output / f"server-{generation}.log"
                process = (Native(root / artifact.executable(target), data, logs) if native else
                           Runtime(image, root, data, logs, user=user,
                                   arch="arm64" if target.startswith("aarch64") else "amd64"))
                try:
                    process.start()
                    artifact.require(process.binary("--version").strip() == f"sparkles {version}",
                                     "installed version mismatch")
                    artifact.require(process.binary("--help").strip(), "missing installed help")
                    artifact.require(".TH" in process.binary("tools", "man"), "missing installed man page")
                    for shell in ("bash", "zsh", "fish"):
                        artifact.require(process.binary("tools", "completions", shell).strip(), "missing completion")
                    artifact.require(json.loads(process.binary("tools", "openapi")) ==
                                     json.loads((root / artifact.DOC / "openapi.json").read_text()),
                                     "installed OpenAPI differs from archive")
                    info, _ = process.request("/api/v1/server")
                    info = json.loads(info)
                    artifact.require(info["version"] == version and info["formats"], "missing server identity")
                    receipt[f"server_{generation}"] = {"version": info["version"], "formats": info["formats"]}
                    for asset, types in (("index.html", {"text/html"}),
                                         (record["ui"]["script"], {"application/javascript", "text/javascript"}),
                                         (record["ui"]["wasm"], {"application/wasm"})):
                        payload, mime = process.request("/ui/" if asset == "index.html" else "/ui/" + asset)
                        artifact.require(mime in types and hashlib.sha256(payload).hexdigest() ==
                                         record["ui"]["files"][asset], "wrong embedded UI asset")
                    exercise(process, generation)
                    process.stop()
                finally:
                    process.cleanup()
            receipt["passed"] = True
    finally:
        (output / "receipt.json").write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--checksums", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--target", choices=artifact.BUILDERS, default=artifact.TARGET)
    parser.add_argument("--runtime", choices=[*artifact.IMAGES["runtimes"], "native"], required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    smoke(args.archive, args.checksums, args.version, args.runtime, args.out, args.target)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        raise SystemExit(f"server-installed-smoke: {error}")

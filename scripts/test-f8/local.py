"""Disposable, authenticated loopback server for installed-binary tests."""

import base64
import hashlib
import json
import os
import secrets
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from sparkles_test_server import (
    DIRECT_HTTP,
    stop_server,
    wait_for_listener,
    wait_for_ready,
)

if not __debug__:
    raise RuntimeError("These checks require Python assertions")


def until(read, ready, timeout=30):
    deadline = time.monotonic() + timeout
    while True:
        result = read()
        if ready(result):
            return result
        if time.monotonic() >= deadline:
            raise TimeoutError(f"condition unmet, last response {result}")
        time.sleep(0.05)


def digest(file):
    sha = hashlib.sha256()
    with file.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            sha.update(chunk)
    return sha.hexdigest()


class Installation:
    def __init__(self, binary, root):
        self.binary = binary.resolve(strict=True)
        self.root = root
        self.env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("SPARKLES_", "XDG_", "OTEL_"))
        }
        self.env.update(
            HOME=str(root),
            XDG_CONFIG_HOME=str(root / "config"),
            RUST_LOG="info",
            NO_COLOR="1",
        )
        self.tokens = {}
        self.basic = {}
        self.password_hashes = {}
        self.policy = root / "auth.toml"

    def grants(self, **datasets):
        config = ["version = 1", "[anonymous]", "datasets = {}"]
        for user, access in dict(operator=None, **datasets).items():
            token = self.tokens.setdefault(user, "spk_" + secrets.token_urlsafe(32))
            hashed = hashlib.sha256(token.encode()).hexdigest()
            config.extend(
                ["[[tokens]]", f'name = "{user}"', f'hash = "sha256:{hashed}"']
            )
            if access is None:
                config.append('server = ["server-admin"]')
            else:
                values = ", ".join(f'{ds} = "{level}"' for ds, level in access.items())
                config.append(f"datasets = {{ {values} }}")
        self.policy.write_text("\n".join(config) + "\n")

    def user(self, name, grants):
        # Policy rewrites must change only grants, keeping the login stable.
        if name not in self.basic:
            password = secrets.token_urlsafe(32)
            self.password_hashes[name] = self.cli(
                "auth", "hash", stdin=password + "\n"
            ).strip()
            encoded = base64.b64encode(f"{name}:{password}".encode()).decode()
            self.basic[name] = "Basic " + encoded
        hashed = self.password_hashes[name]
        values = ", ".join(f'{ds} = "{level}"' for ds, level in grants.items())
        with self.policy.open("a") as stream:
            stream.write(
                f'[[users]]\nname = "{name}"\npassword = "{hashed}"\ndatasets = {{ {values} }}\n'
            )

    def cli(self, *args, timeout=120, stdin=None):
        p = subprocess.run(
            [self.binary, *args],
            check=False,
            input=stdin,
            env=self.env,
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if p.returncode:
            raise RuntimeError(f"{args}: {p.stderr}")
        return p.stdout

    @contextmanager
    def serve(self, data, *flags, timeout=60):
        log = self.root / "server.log"
        args = [
            self.binary,
            "serve",
            "--data",
            data,
            "--host",
            "127.0.0.1",
            "--port",
            "0",
        ]
        if self.policy.exists():
            args.extend(["--auth-config", self.policy])
        with log.open("w") as stream:
            process = subprocess.Popen(
                [*args, *flags],
                stdout=stream,
                stderr=stream,
                env=self.env,
                cwd=self.root,
            )
            try:
                deadline = time.monotonic() + timeout
                self.pid = process.pid
                self.url = wait_for_listener(
                    process, log, deadline, poll_interval=0.001
                )
                wait_for_ready(process, self.url, log, deadline, poll_interval=0.001)
                yield self
            except Exception:
                print(log.read_text()[-1800:], file=sys.stderr)
                raise
            finally:
                stop_server(process, 20)
        assert process.returncode == 0, process.returncode

    def http(
        self,
        method,
        path,
        body=None,
        *,
        user="operator",
        expect=range(200, 300),
        mime="application/json",
        headers=None,
        timeout=30,
    ):
        fields = {"Content-Type": mime, **(headers or {})}
        if user in self.basic:
            fields["Authorization"] = self.basic[user]
        elif self.tokens:
            fields["Authorization"] = "Bearer " + self.tokens[user]
        if body is not None:
            body = (body if isinstance(body, str) else json.dumps(body)).encode()
        request = Request(self.url + path, data=body, headers=fields, method=method)
        try:
            response = DIRECT_HTTP.open(request, timeout=timeout)
        except HTTPError as error:
            response = error
        with response:
            raw = response.read()
            assert response.status in expect, (method, path, response.status, raw[:500])
            if raw and response.headers.get_content_type().endswith(("/json", "+json")):
                return json.loads(raw)
            return raw

    def query(self, ds, text, suffix="", **opts):
        return self.http(
            "POST",
            f"/{ds}/sparql{suffix}",
            text,
            mime="application/sparql-query",
            headers={"Accept": "application/sparql-results+json"},
            **opts,
        )

    def update(self, ds, text, suffix="", **opts):
        return self.http(
            "POST",
            f"/{ds}/update{suffix}",
            text,
            mime="application/sparql-update",
            **opts,
        )

    def history(self, ds):
        return self.http("GET", f"/$/history/{ds}")

    def compact(self, ds):
        history = self.history(ds)
        current = next(g["name"] for g in history["generations"] if g["current"])
        self.http("POST", f"/$/compact/{ds}")
        until(
            lambda: self.history(ds),
            lambda h: any(
                g["current"] and g["name"] != current for g in h["generations"]
            ),
        )


@contextmanager
def receiver(handler):
    from http.server import HTTPServer
    from threading import Thread

    with HTTPServer(("127.0.0.1", 0), handler) as server:
        worker = Thread(target=server.serve_forever, args=(0.05,))
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            worker.join()

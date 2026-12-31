#!/usr/bin/env python3
"""Check the installed chart, overlays and Compose file without a running server."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

from render import CATALOG, VOLUME

ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "deploy/helm/sparkles"
KUSTOMIZE = ROOT / "deploy/kustomize"


def run(*cmd, data=None):
    return subprocess.check_output(cmd, input=data, text=True, cwd=ROOT)


def pod(manifest):
    return json.loads(
        run(
            "yq",
            "-o=json",
            'select(.kind == "StatefulSet").spec.template.spec',
            data=manifest,
        )
    )


def verify(spec):
    assert spec["enableServiceLinks"] is False
    container = spec["containers"][0]
    args = container["args"]
    assert args[args.index("--data-dir") + 1] == CATALOG
    mounts = {m["name"]: m for m in container["volumeMounts"]}
    assert mounts["data"]["mountPath"] == VOLUME
    assert all(
        m["readOnly"] and "subPath" not in m
        for name, m in mounts.items()
        if name not in ("data", "tmp")
    )
    assert (
        spec["securityContext"]["fsGroup"]
        == spec["securityContext"]["runAsGroup"]
        == 10001
    )
    volumes = {v["name"]: v for v in spec["volumes"]}
    assert volumes["tmp"]["emptyDir"] == {}
    for volume in volumes.values():
        if "secret" in volume:
            assert volume["secret"]["defaultMode"] == 0o440
    return args, volumes


def preflight(spec):
    init = spec["initContainers"][0]
    assert init["name"] == "catalog-check"
    assert init["workingDir"] == VOLUME
    assert init["volumeMounts"] == [
        {"name": "data", "mountPath": VOLUME, "readOnly": True}
    ]
    with tempfile.TemporaryDirectory() as root:

        def check(legacy):
            proc = subprocess.run(
                init["command"] + init["args"],
                cwd=root,
                text=True,
                capture_output=True,
                check=False,
            )
            assert proc.returncode == int(legacy), proc.stderr
            if legacy:
                assert "Migrate" in proc.stderr

        (Path(root) / "lost+found").mkdir()
        check(False)
        for name in ("config.json", "secrets.key"):
            marker = Path(root) / name
            marker.touch()
            check(True)
            marker.unlink()
        (Path(root) / "databases").mkdir()
        check(True)
        (Path(root) / "catalog").mkdir()
        (Path(root) / "databases").rename(Path(root) / "catalog/databases")
        check(False)


def compose(locked):
    cmd = ["docker", "compose", "-f", "compose.yaml"]
    if locked:
        override = "deploy/compose.locked.yaml"
        cmd += ["-f", override]
        # Compose 2 omits false bind options from its JSON. Require the
        # explicit declaration as well as checking both rendered mounts.
        option = '.x-locked.volumes[] | select(.target == "/run/secrets/sparkles").bind.create_host_path'
        assert json.loads(run("yq", "-o=json", option, override)) is False
    with tempfile.TemporaryDirectory() as directory:
        (Path(directory) / "custom.yaml").write_text(
            "version: 1\nserver:\n  watchConfig: false\npinned: [watchConfig]\n"
        )
        env = dict(
            os.environ,
            SPARKLES_CONFIG_DIR=directory,
            SPARKLES_CONFIG_NAME="custom.yaml",
            SPARKLES_STOP_GRACE_PERIOD="47s",
            SPARKLES_SECRET_DIR=directory + "/keys",
        )
        services = json.loads(
            subprocess.check_output(
                [*cmd, "--profile", "*", "config", "--format", "json"],
                env=env,
                cwd=ROOT,
            )
        )["services"]
    for name in ("sparkles", "sparkles-ocr"):
        service = services[name]
        assert service["read_only"] and service["stop_grace_period"] == "47s"
        args = service["command"]
        assert args[args.index("--data-dir") + 1] == CATALOG
        assert args[args.index("--config") + 1] == "/etc/sparkles/config/custom.yaml"
        assert not any(arg.startswith("--watch-config") for arg in args)
        assert ("--pdf-ocr-models" in args) == (name == "sparkles-ocr")
        mounts = {v["target"]: v for v in service["volumes"]}
        assert mounts["/etc/sparkles/config"]["read_only"]
        assert mounts[VOLUME]["type"] == "volume" and not mounts[VOLUME].get(
            "read_only"
        )
        secrets = "/run/secrets/sparkles"
        assert (secrets in mounts) == ("--lock-config" in args) == locked
        assert ("SPARKLES_ALLOW_OPEN_NETWORK" in service["environment"]) != locked
        if locked:
            assert mounts[secrets]["source"] == directory + "/keys"
            assert mounts[secrets]["read_only"]
            assert mounts[secrets]["bind"].get("create_host_path", False) is False
            assert args[args.index("--auth-config") + 1] == secrets + "/auth.toml"
            assert (
                args[args.index("--secrets-key") + 1]
                == "ring-file:" + secrets + "/ring.json"
            )


def main():
    # Leave the generator's diff visible in CI when the base drifts.
    subprocess.run([KUSTOMIZE / "generate.sh", "--check"], cwd=ROOT, check=True)
    for directory in ("base", "overlays/dev", "overlays/prod-locked"):
        spec = pod(run("kubectl", "kustomize", KUSTOMIZE / directory))
        args, volumes = verify(spec)
        assert args[args.index("--config") + 1] == "/etc/sparkles/config/sparkles.json"
        env = {item["name"] for item in spec["containers"][0]["env"]}
        dev = directory == "overlays/dev"
        if dev:
            assert not spec.get("initContainers")
        else:
            preflight(spec)
        assert ("SPARKLES_ALLOW_OPEN_NETWORK" in env) == dev
        assert ("--auth-config" in args) == ("auth" in volumes) == (not dev)
        locked = directory == "overlays/prod-locked"
        assert ("--lock-config" in args) == ("sealing" in volumes) == locked
        if locked:
            assert (
                args[args.index("--secrets-key") + 1]
                == "ring-file:/run/secrets/sparkles/sealing/ring.json"
            )

    helm = ["helm", "template", "sparkles", CHART]
    manifest = run(*helm, "-f", CHART / "ci/locked-values.yaml")
    spec = pod(manifest)
    args, volumes = verify(spec)
    preflight(spec)
    assert "--watch-config" not in args and "--shutdown-grace" not in args
    assert volumes["plan"]["configMap"]["name"] == "sparkles-plan"
    assert "config" not in volumes and "kind: Secret" not in manifest
    for flag, key in (
        ("--config", "sparkles.yaml"),
        ("--settings", "settings.json"),
        ("--model-config", "models.json"),
        ("--rate-limit-config", "rate-limits.json"),
    ):
        assert args[args.index(flag) + 1] == f"/etc/sparkles/plan/{key}"
    assert "--read-only" in args and "--lock-config" in args
    assert args.count("--outbound-allow") == 2
    assert args[args.index("--bolt-bind") + 1] == "0.0.0.0:7687"
    assert manifest.count("targetPort: bolt") == 2
    assert args[args.index("--secrets-key") + 1].startswith("ring-file:")
    env = {item["name"]: item for item in spec["containers"][0]["env"]}
    assert env["BACKUP_KEY"]["valueFrom"]["secretKeyRef"] == {
        "name": "sparkles-repository",
        "key": "master",
    }
    declared = {
        "data": CATALOG,
        "host": "0.0.0.0",
        "port": 3131,
        "timeout": 60,
        "watchConfig": False,
        "shutdownGrace": 27,
    }
    document = {
        "version": 1,
        "server": declared,
        "pinned": list(declared),
        "settings": {
            "datasets": {"tokens": {"prefixes": {"key": "https://example.org/ns#"}}}
        },
        "connections": {
            "format": 1,
            "connections": {"key": {"kind": "sqlite", "path": "/srv/db.sqlite"}},
        },
    }
    manifest = run(
        *helm,
        "-f",
        "-",
        data=json.dumps(
            {
                "server": {"allowOpenNetwork": True},
                "config": document,
            }
        ),
    )
    config = run(
        "yq", "-r", 'select(.kind == "ConfigMap").data["sparkles.json"]', data=manifest
    )
    assert json.loads(config) == document
    assert pod(manifest)["enableServiceLinks"] is False
    server = pod(manifest)["containers"][0]
    assert server["ports"][0]["containerPort"] == 3131
    assert "port: 3131" in manifest
    for flag in (
        "--data-dir",
        "--host",
        "--port",
        "--timeout",
        "--shutdown-grace",
        "--watch-config",
    ):
        assert not any(arg.startswith(flag) for arg in server["args"]), flag
    # --set ports are integers while Helm may decode file values as floats.
    custom = run(
        *helm, "--set", "server.allowOpenNetwork=true,bolt.enabled=true,bolt.port=9191"
    )
    assert "0.0.0.0:9191" in pod(custom)["containers"][0]["args"]
    for setting in (
        "podSecurityContext.runAsUser=10002",
        "securityContext.runAsUser=2000",
        "existingConfigMap=empty,configKeys.config=",
        "configKeys.settings=foo",
        "config.version=1,config.server.watchConfig=false,server.watchConfig=true",
        "config.version=1,config.server.port=3333,server.port=3030",
        "config.version=1,config.server.shutdownGrace=36",
        "config.version=1,config.server.data=/var/lib/sparkles",
        "config.version=1,config.auth.tokens[0].hash=private",
        "config.version=1,config.server.secretsKey=private",
        "config.version=1,config.models.providers.a.apiKey=private",
        "config.version=1,config.connections.a.password=private",
        "config.version=1,config.connections.a.kind=s3,config.connections.a.auth=private",
        "config.version=1,config.connections.a.endpoint=https://user:private@host",
        "settings.notifications.channels.a.password=private",
        "settings.datasets.tokens=private",
        "settings.datasets.tokens.password=private",
        "config.version=1,config.connections.connections.key.token=private",
        "config.version=1,config.instances.key.token=private",
        "config.version=1,config.instances.qa.url=https://qa.example.org/path?x=private",
        "config.version=1,config.instances.qa.url=https://user:private@qa.example.org",
        "models.config.providers.key.endpoint=https://host/api?v=1",
        "config.version=1,config.settings.server.notifications.channels.key.url=https://host/hook#private",
        "settings.server.notifications.channels.key.url=https://host/hook?ToKeN=private",
        "settings.server.notifications.baseUrl=https://host/app?session_token=DUMMY",
        "settings.server.notifications.channels.phone.server=https://host/ntfy?refresh_token=DUMMY",
        "config.version=1,config.sources.resources[0].versions[0].distributions[0].url=https://host/data?session_token=DUMMY",
        "config.version=1,config.settings.server.notifications.baseUrl=https://host/app?view=1",
        "config.version=1,config.settings.server.notifications.channels.phone.server=https://host/ntfy#topic",
        "config.version=1,config.sources.resources[0].versions[0].distributions[0].url=https://host/data?version=1",
        # Prefix IRIs permit queries, so these cases exercise the generic credential filter.
        *(
            f"config.version=1,config.settings.defaults.prefixes.ex=https://host/path?x=1&{param}=private"
            for param in (
                "token",
                "API_KEY",
                "apiKey",
                "key",
                "secret",
                "Password",
                "access_token",
                "SESSION_TOKEN",
                "refreshToken",
                "Sig",
                "X-Amz-Signature",
            )
        ),
        "models.config.models.providers.gw.apiKey.secret=gw,models.config.models.providers.gw.apiKey.value=private",
        "settings.nested[0].key=private",
        "rateLimits.classes.query.token=private",
        "podSecurityContext.fsGroup=0",
        "securityContext.runAsGroup=2000",
        "secretsKey.source=env",
        "secretsKey.key=../secret",
        "secretsKey.source=ring-file",
        "config.version=1,existingConfigMap=duplicate",
        "bolt.enabled=true,bolt.port=3030",
    ):
        bad = subprocess.run(
            [*helm, "--set", "server.allowOpenNetwork=true", "--set", setting],
            capture_output=True,
            check=False,
        )
        assert bad.returncode != 0, setting
        if "DUMMY" in setting:
            assert b"must omit queries and fragments" in bad.stderr
            assert b"DUMMY" not in bad.stdout + bad.stderr
    compose(False)
    compose(True)
    print("Helm, Kustomize and Compose packaging checks passed")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Check the installed chart, overlays and Compose file without a running server."""

import json
import subprocess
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
    container = spec["containers"][0]
    args = container["args"]
    assert args[args.index("--data") + 1] == CATALOG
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


def main():
    run(KUSTOMIZE / "generate.sh", "--check")
    for directory in ("base", "overlays/dev", "overlays/prod-locked"):
        spec = pod(run("kubectl", "kustomize", KUSTOMIZE / directory))
        args, volumes = verify(spec)
        assert args[args.index("--config") + 1] == "/etc/sparkles/config/sparkles.json"
        env = {item["name"] for item in spec["containers"][0]["env"]}
        dev = directory == "overlays/dev"
        assert ("SPARKLES_ALLOW_OPEN_NETWORK" in env) == dev
        assert ("--auth-config" in args) == ("auth" in volumes) == (not dev)
        locked = directory == "overlays/prod-locked"
        assert ("--lock-config" in args) == ("sealing" in volumes) == locked
        if locked:
            assert (
                args[args.index("--secrets-key") + 1]
                == "ring-file:/run/secrets/sparkles/sealing/ring.json"
            )

    helm = ["helm", "template", "test", CHART]
    manifest = run(*helm, "-f", CHART / "ci/locked-values.yaml")
    spec = pod(manifest)
    args, volumes = verify(spec)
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
    for setting in (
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
    services = json.loads(
        run("docker", "compose", "--profile", "*", "config", "--format", "json")
    )["services"]
    for name in ("sparkles", "sparkles-ocr"):
        service = services[name]
        assert service["read_only"]
        args = service["command"]
        assert args[args.index("--data") + 1] == CATALOG
        assert args[args.index("--config") + 1].startswith("/etc/sparkles/config/")
        mounts = {v["target"]: v for v in service["volumes"]}
        assert mounts["/etc/sparkles/config"]["read_only"]
        assert mounts[VOLUME]["type"] == "volume" and not mounts[VOLUME].get(
            "read_only"
        )
    print("Helm, Kustomize and Compose packaging checks passed")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Exercise the package templates against one serve plan. Requires Helm, yq and Nix."""

import argparse
import json
import os
import shlex
import subprocess
import tempfile
from pathlib import Path

from render import CATALOG, VOLUME, render

ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "deploy/helm/sparkles"


def run(*cmd, data=None):
    return subprocess.check_output(cmd, input=data, text=True, cwd=ROOT)


def helm(values):
    manifest = run(
        "helm", "template", "example", CHART, "-f", "-", data=json.dumps(values)
    )
    return json.loads(
        run("yq", "-o=json", 'select(.kind == "StatefulSet").spec', data=manifest)
    )


def nix(options):
    expr = """
    let system = import <nixpkgs/nixos> {
      configuration = { pkgs, ... }: {
        imports = [ ./nix/module.nix ];
        services.sparkles = (builtins.fromJSON OPTIONS) // { package = pkgs.hello; };
        system.stateVersion = "25.11";
      };
    };
    in with system.config.systemd.services; {
      args = sparkles.serviceConfig.ExecStart;
      timeout = sparkles.serviceConfig.TimeoutStopSec;
      restart = sparkles.serviceConfig.Restart;
      probe = sparkles-ready.serviceConfig.ExecStart;
    }
    """.replace("OPTIONS", json.dumps(json.dumps(options)))
    return json.loads(
        run("nix-instantiate", "--eval", "--strict", "--json", "--expr", expr)
    )


def check(plan):
    packages = render(plan)
    srv = plan["server"]
    port, grace = srv["port"], int(srv["shutdownGrace"])
    addr = f"127.0.0.1:{port}"
    compose = packages["compose"]["services"]
    assert set(compose) == {"volume-init", "sparkles"}
    service = compose["sparkles"]
    assert service["read_only"] and service["tmpfs"] == ["/tmp"]
    assert f"sparkles-data:{VOLUME}" in service["volumes"]
    assert service["ports"] == [f"{addr}:{port}"]
    assert service["stop_grace_period"] == f"{grace + 15}s"
    assert service["restart"] == "unless-stopped" and "deploy" not in service
    probe = ["server", "ready", "--quiet", "--timeout", "4", "--server"]
    assert service["healthcheck"]["test"] == ["CMD", "sparkles", *probe, addr]
    sts = helm(packages["helm"])
    pod = sts["template"]["spec"]
    assert sts["replicas"] == 1 and pod["terminationGracePeriodSeconds"] == grace + 15
    container = pod["containers"][0]
    assert "memory" not in container["resources"].get("limits", {})
    assert container["readinessProbe"]["httpGet"]["path"] == "/api/v1/server/ready"
    assert container["livenessProbe"]["httpGet"]["path"] == "/api/v1/server/live"
    assert container["ports"][0]["containerPort"] == port
    unit = nix(packages["nix"])
    assert unit["timeout"] == grace + 15 and unit["restart"] == "on-failure"
    assert shlex.split(unit["probe"])[1:] == [*probe, f"http://{addr}"]
    for args in (service["command"], container["args"], shlex.split(unit["args"])):
        assert args[args.index("--data-dir") + 1] == CATALOG
        assert "--settings" not in args
        assert args[args.index("--host") + 1] == srv["host"]
        assert args[args.index("--port") + 1] == str(port)
        assert args[args.index("--shutdown-grace") + 1] == str(grace)
        assert args[args.index("--config") + 1] == "/etc/sparkles/plan/deployment.json"
        assert args.count("--watch-config") == int(srv["watchConfig"])
        assert args.count("--watch-config=false") == int(not srv["watchConfig"])
        for flag in (
            "--cache-mb",
            "--result-cache-mb",
            "--query-memory-mb",
            "--total-query-memory-mb",
        ):
            assert flag not in args
    print(
        f"Compose, Helm and NixOS match for port {port}, watchConfig={srv['watchConfig']}, grace={grace}s"
    )


def check_pinned(sparkles, env, compose):
    # Use the stock packages, without deploy/render.py first copying resolved
    # values into package options. Stand in for the mounts and Compose defaults.
    server = {
        "host": "0.0.0.0",
        "port": 3030,
        "data": CATALOG,
        "watchConfig": False,
        "timeout": 127,
        "shutdownGrace": 24,
    }
    doc = {"version": 1, "server": server, "pinned": list(server)}
    sts = helm({"config": doc, "server": {"allowOpenNetwork": True}})
    unit = nix({"enable": True, "config": doc, "allowOpenNetwork": True})
    assert unit["timeout"] == 39
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "sparkles.json"
        path.write_text(json.dumps(doc))
        command = compose["command"].copy()
        command[command.index("--log-format") + 1] = "text"
        for args in (
            shlex.split(unit["args"])[1:],
            sts["template"]["spec"]["containers"][0]["args"],
            command,
        ):
            args[args.index("--config") + 1] = str(path)
            plan = json.loads(
                subprocess.check_output(
                    [sparkles, *args, "--dry-run"],
                    env=dict(env, SPARKLES_ALLOW_OPEN_NETWORK="1"),
                )
            )
            assert all(plan["server"][k] == v for k, v in server.items()), args
    print("Pinned document settings survive stock Compose, Helm and NixOS arguments")


def check_instances(sparkles, env):
    doc = {
        "version": 1,
        "instances": {
            "qa": {"kind": "remote", "environment": "staging", "url": "https://qa.test/graphs"},
            "key": {"kind": "remote", "environment": "prod", "url": "https://west.test:8443"},
        },
        "web": {"name": "east", "environment": "prod", "publish": ["qa", "key"]},
    }
    values = {"config": doc, "server": {"allowOpenNetwork": True}}
    manifest = run("helm", "template", "example", CHART, "-f", "-", data=json.dumps(values))
    mounted = run("yq", '-r', 'select(.kind == "ConfigMap").data["sparkles.json"]', data=manifest)
    assert json.loads(mounted) == doc
    assert "/etc/sparkles/config/sparkles.json" in helm(values)["template"]["spec"]["containers"][0]["args"]
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "sparkles.json"
        for body in [json.dumps(doc), mounted]:
            path.write_text(body)
            cmd = [sparkles, "serve", "--dry-run", "--config", str(path)]
            plan = json.loads(subprocess.check_output(cmd, env=env))
            assert plan["web"] == doc["web"] and plan["instances"] == doc["instances"]
    print("Standalone and mounted Helm workbench instances match")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sparkles", default="sparkles")
    args = parser.parse_args()

    env = {k: v for k, v in os.environ.items() if not k.startswith("SPARKLES_")}
    check_instances(args.sparkles, env)
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "deployment.json"
        doc = json.loads((ROOT / "deploy/deployment.json").read_text())
        cmd = [args.sparkles, "serve", "--dry-run", "--config", str(path)]
        for watch in (False, True):
            doc["server"]["watchConfig"] = watch
            path.write_text(json.dumps(doc))
            assert (
                subprocess.run(
                    cmd, env=env, capture_output=True, check=False
                ).returncode
                != 0
            )
            plan = json.loads(
                subprocess.check_output([*cmd, "--allow-open-network"], env=env)
            )
            check(plan)
    explicit = nix({"enable": True, "cacheMb": 0, "resultCacheMb": 8})
    assert "--cache-mb 0 --result-cache-mb 8" in explicit["args"]
    for override in (
        "persistence.accessModes[0]=ReadWriteMany",
        "server.extraArgs[0]=--port=1",
        "terminationGracePeriodSeconds=21",
    ):
        bad = subprocess.run(
            [
                "helm",
                "template",
                "example",
                CHART,
                "--set",
                "server.allowOpenNetwork=true",
                "--set",
                override,
            ],
            capture_output=True,
            check=False,
        )
        assert bad.returncode != 0
    default = json.loads(run("yq", "-o=json", ".services.sparkles", "compose.yaml"))
    check_pinned(args.sparkles, env, default)
    assert CATALOG in default["command"] and "--config" in default["command"]
    assert default["ports"][0].startswith("127.0.0.1:")
    assert default["environment"]["SPARKLES_ALLOW_OPEN_NETWORK"] == "1"
    for file in ("Dockerfile", "nix/image.nix"):
        image = "\n".join(
            line
            for line in (ROOT / file).read_text().splitlines()
            if not line.lstrip().startswith("#")
        )
        assert '"0.0.0.0"' in image and "SPARKLES_ALLOW_OPEN_NETWORK" not in image
        assert "--allow-open-network" not in image
    print(
        "Explicit cache values, volume, exposure, listener and termination checks passed"
    )


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Render one validated Sparkles deployment for Compose, Helm and NixOS."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

CONFIG = "/etc/sparkles/plan"
DEPLOYMENT = CONFIG + "/deployment.json"
AUTH = "/etc/sparkles/auth/auth.toml"


def render(plan, image="sparkles:latest"):
    """Keep the versioned input mounted. The server revalidates it on restart."""
    if plan["version"] != 1:
        raise ValueError("unsupported plan version")
    server = plan["server"]
    port = server["port"]
    grace = server["shutdownGrace"]
    timeout = server["timeout"]
    if (
        server["host"] != "0.0.0.0"
        or not port
        or server["unixSocket"]
        or server["metricsAddr"]
    ):
        raise ValueError("packages need one TCP listener on 0.0.0.0 with a fixed port")
    if server["data"] != "/data":
        raise ValueError("packages store their data under /data")
    if not float(grace).is_integer() or not float(timeout).is_integer() or timeout <= 0:
        raise ValueError("NixOS needs whole seconds and a positive query timeout")
    grace, timeout = int(grace), int(timeout)
    refs = plan["references"]
    if plan["secretReferences"]:
        raise ValueError("use mounted policy files for package secrets")
    if server["auth"] and refs.get("authConfig") != AUTH:
        raise ValueError(f"mount authentication at {AUTH}")
    if not server["auth"] and not server["allowOpenNetwork"]:
        raise ValueError("an open listener needs explicit consent")

    def mounted(path, root):
        if not path.startswith(root + "/") or ".." in Path(path).parts:
            raise ValueError(f"file outside the {root} mount")

    for key, path in refs.items():
        if key != "authConfig":
            mounted(path, CONFIG)
    for ds in plan["datasets"].values():
        storage = ds["storage"]
        if isinstance(storage, dict):
            mounted(storage["persistent"], "/data")
        for kind in ("text", "geo", "guard"):
            setting = ds.get(kind)
            if isinstance(setting, dict):
                file = setting["file"]
                if "fusekiConfig" in refs and file.startswith("/data/fuseki/"):
                    continue
                mounted(file, CONFIG)

    watch = "--watch-config" if server["watchConfig"] else "--watch-config=false"
    common = ["--deployment", DEPLOYMENT]
    stop = grace + 15
    command = [
        "serve",
        *common,
        "--host",
        server["host"],
        "--port",
        str(port),
        "--shutdown-grace",
        str(grace),
        watch,
    ]
    volumes = ["sparkles-data:/data", f"./plan:{CONFIG}:ro"]
    if server["auth"]:
        volumes.append("./auth:/etc/sparkles/auth:ro")
    if server["allowOpenNetwork"]:
        command.append("--allow-open-network")
    compose = {
        "services": {
            "sparkles": {
                "image": image,
                "command": command,
                "ports": [f"127.0.0.1:{port}:{port}"],
                "volumes": volumes,
                "restart": "unless-stopped",
                "stop_grace_period": f"{stop}s",
                "healthcheck": {
                    "test": [
                        "CMD",
                        "sparkles",
                        "ping",
                        "--quiet",
                        "--timeout",
                        "4",
                        f"127.0.0.1:{port}",
                    ],
                    "interval": "30s",
                    "timeout": "5s",
                    "start_period": "5m",
                },
            }
        },
        "volumes": {"sparkles-data": {}},
    }
    helm = {
        "server": {
            "port": port,
            "shutdownGrace": grace,
            "watchConfig": server["watchConfig"],
            "allowOpenNetwork": server["allowOpenNetwork"],
            "extraArgs": [*common, watch],
        },
        "service": {"port": port},
        "terminationGracePeriodSeconds": stop,
        "extraVolumes": [{"name": "plan", "secret": {"secretName": "sparkles-plan"}}],
        "extraVolumeMounts": [{"name": "plan", "mountPath": CONFIG, "readOnly": True}],
    }
    nix = {
        "enable": True,
        "dataDir": "/data",
        "listenAddress": server["host"],
        "port": port,
        "watchConfig": server["watchConfig"],
        "allowOpenNetwork": server["allowOpenNetwork"],
        "queryTimeout": timeout,
        "shutdownGrace": grace,
        "extraArgs": common,
    }
    if "settings" in refs:
        nix["settingsFile"] = refs["settings"]
    if server["auth"]:
        helm["auth"] = {
            "enabled": True,
            "existingSecret": "sparkles-auth",
            "key": "auth.toml",
        }
        nix["auth"] = {"configFile": AUTH}
    return {"compose": compose, "helm": helm, "nix": nix}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("deployment", type=Path)
    parser.add_argument("--sparkles", default="sparkles")
    parser.add_argument(
        "--image", default="sparkles:latest", help="Compose server image"
    )
    parser.add_argument("--allow-open-network", action="store_true")
    args = parser.parse_args()
    cmd = [args.sparkles, "serve", "--dry-run", "--deployment", str(args.deployment)]
    if args.allow_open_network:
        cmd.append("--allow-open-network")
    # Do not bake the render host's environment or memory profile into the packages.
    env = {k: v for k, v in os.environ.items() if not k.startswith("SPARKLES_")}
    result = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, check=False)
    if result.returncode:
        return result.returncode
    try:
        output = render(json.loads(result.stdout), args.image)
    except (KeyError, ValueError) as e:
        parser.error(str(e))
    json.dump(output, sys.stdout, indent=2)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())

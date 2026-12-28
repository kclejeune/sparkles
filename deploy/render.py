#!/usr/bin/env python3
"""Render one validated Sparkles deployment for Compose, Helm and NixOS."""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

CONFIG = "/etc/sparkles/plan"
VOLUME = "/var/lib/sparkles"
CATALOG = VOLUME + "/catalog"
AUTH = "/etc/sparkles/auth/auth.toml"


def render(plan, image="sparkles:latest", filename="deployment.json"):
    """Keep the versioned input mounted. The server revalidates it on restart."""
    deployment = f"{CONFIG}/{filename}"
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
    if server["data"] != CATALOG:
        raise ValueError(f"packages store their data under {CATALOG}")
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
            mounted(storage["persistent"], CATALOG)
        for kind in ("text", "geo", "guard"):
            setting = ds.get(kind)
            if isinstance(setting, dict):
                file = setting["file"]
                if "fusekiConfig" in refs and file.startswith(CATALOG + "/fuseki/"):
                    continue
                mounted(file, CONFIG)

    watch = "--watch-config" if server["watchConfig"] else "--watch-config=false"
    stop = grace + 15
    command = [
        "serve",
        "--config",
        deployment,
        "--data-dir",
        CATALOG,
        "--host",
        server["host"],
        "--port",
        str(port),
        "--shutdown-grace",
        str(grace),
        watch,
    ]
    volumes = [f"sparkles-data:{VOLUME}", f"./plan:{CONFIG}:ro"]
    if server["auth"]:
        volumes.append("./auth:/etc/sparkles/auth:ro")
    if server["allowOpenNetwork"]:
        command.append("--allow-open-network")
    compose = {
        "services": {
            "volume-init": {
                "image": "busybox:1.37",
                "network_mode": "none",
                "read_only": True,
                "cap_drop": ["ALL"],
                "cap_add": ["CHOWN"],
                "volumes": [volumes[0]],
                "command": [
                    "sh",
                    "-ec",
                    (
                        f"cd {VOLUME}\n"
                        "if test -e config.json || test -d databases || test -e secrets.key; then\n"
                        '  echo "Migrate the old volume into catalog before starting Sparkles" >&2\n'
                        "  exit 1\nfi\nchown 10001:10001 .\n"
                    ),
                ],
            },
            "sparkles": {
                "depends_on": {
                    "volume-init": {"condition": "service_completed_successfully"}
                },
                "read_only": True,
                "tmpfs": ["/tmp"],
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
                        "server",
                        "ready",
                        "--quiet",
                        "--timeout",
                        "4",
                        "--server",
                        f"127.0.0.1:{port}",
                    ],
                    "interval": "30s",
                    "timeout": "5s",
                    "start_period": "5m",
                },
            },
        },
        "volumes": {"sparkles-data": {}},
    }
    helm = {
        "server": {
            "port": port,
            "shutdownGrace": grace,
            "watchConfig": server["watchConfig"],
            "allowOpenNetwork": server["allowOpenNetwork"],
        },
        "service": {"port": port},
        "terminationGracePeriodSeconds": stop,
        "existingConfigMap": "sparkles-plan",
        "configKeys": {"config": filename},
    }
    nix = {
        "enable": True,
        "dataDir": CATALOG,
        "listenAddress": server["host"],
        "port": port,
        "watchConfig": server["watchConfig"],
        "allowOpenNetwork": server["allowOpenNetwork"],
        "queryTimeout": timeout,
        "shutdownGrace": grace,
        "configFile": deployment,
    }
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
    cmd = [args.sparkles, "serve", "--dry-run", "--config", str(args.deployment)]
    if args.allow_open_network:
        cmd.append("--allow-open-network")
    # Do not bake the render host's environment or memory profile into the packages.
    env = {k: v for k, v in os.environ.items() if not k.startswith("SPARKLES_")}
    result = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, check=False)
    if result.returncode:
        return result.returncode
    try:
        output = render(json.loads(result.stdout), args.image, args.deployment.name)
    except (KeyError, ValueError) as e:
        parser.error(str(e))
    json.dump(output, sys.stdout, indent=2)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main())

"""Run the existing E4 pack against a staged CLI and a disposable MCP server."""

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from local import Installation

PACK = Path(__file__).resolve().parents[2] / "testsuite/memory/agent-memory"
HARNESS = PACK / "harness"


def replay(app):
    ids = json.loads((PACK / "manifest.json").read_text())["sharedIds"]
    dataset = ids["datasetName"]
    # The security reviewer sees every graph. Restrict the public token to the
    # same graph names used by the pack's HTTP/MCP equivalence test.
    app.grants(security={dataset: "write"}, public={})
    graphs = [g for k, g in ids["graphs"].items() if not k.endswith("Restricted")]
    with app.policy.open("a") as file:
        file.write(
            f'[[tokens.grants]]\ndataset = "{dataset}"\nlevel = "read"\ngraphs = {json.dumps(graphs)}\n'
        )

    (app.root / "sparkles").symlink_to(app.binary)
    env = dict(
        app.env,
        PATH=str(app.root) + os.pathsep + app.env["PATH"],
        NO_PROXY="127.0.0.1",
        no_proxy="127.0.0.1",
    )
    subprocess.run(
        [
            sys.executable,
            "-B",
            HARNESS / "verify_fixtures.py",
            "--check",
            "--require-cli",
        ],
        check=True,
        env=env,
        timeout=300,
    )
    env.update(
        SPARKLES_WALKTHROUGH_SKIP_VERIFY="1",
        SPARKLES_TOKEN=app.tokens["operator"],
        SPARKLES_SECURITY_TOKEN=app.tokens["security"],
        SPARKLES_PUBLIC_TOKEN=app.tokens["public"],
    )
    with app.serve(app.root / "catalog", "--mcp", "--mcp-allow-update"):
        for name, command in [
            (dataset, [HARNESS / "walkthrough.sh"]),
            (
                dataset + "-py",
                [sys.executable, "-B", HARNESS / "clients/python_walkthrough.py"],
            ),
            (dataset + "-ts", ["node", HARNESS / "clients/ts_walkthrough.mjs"]),
        ]:
            result = subprocess.run(
                [
                    *command,
                    "--live",
                    "--create-dataset",
                    "--server",
                    app.url,
                    "--dataset",
                    name,
                ],
                env=env,
                check=True,
                timeout=120,
                stdout=subprocess.PIPE,
                text=True,
            )
            print(result.stdout, end="")
            # The general walkthrough permits a disabled MCP endpoint. This
            # gate requires its JSON-RPC and all three template assertions.
            if name == dataset:
                assert (
                    "[PASS] Stateless MCP /$/mcp advertises C33 data-change resource templates."
                    in result.stdout
                )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as root:
        replay(Installation(args.binary, Path(root)))


if __name__ == "__main__":
    main()

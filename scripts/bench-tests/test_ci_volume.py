"""Check hosted runner selection and exercise volume setup with simulated mounts."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
GUARD = ("(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name "
         "== github.repository) && vars.SPARKLES_RUNNER_LARGE || 'ubuntu-24.04'")
HOSTED = "runner.environment == 'github-hosted'"


class RunnerPolicy(unittest.TestCase):
    def test_merge_groups_fall_back_to_github_even_when_a_large_runner_is_set(self):
        ci = (WORKFLOWS / "ci.yml").read_text()
        rust = ci.split("\n  rust:\n")[1].split("\n  features:\n")[0]
        self.assertIn("runs-on: ${{ !inputs.github-hosted && github.event_name != 'merge_group' && "
                      + GUARD + " }}", rust)

    def test_large_runners_and_rust_cache_actions_are_mutually_exclusive(self):
        for name, expected in (("ci", 1), ("server-artifacts", 1), ("jvm-bindings", 1),
                               ("node-packages", 3), ("python-wheels", 1)):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            if name != "ci":
                self.assertIn("      - 'scripts/ci-rust-volume.sh'", text)
            large = [line for line in text.splitlines() if "runs-on:" in line and "SPARKLES_RUNNER_LARGE" in line]
            self.assertEqual(len(large), expected, name)
            for line in large:
                self.assertIn("!inputs.github-hosted && ", line)
                self.assertIn(GUARD, line)
                if name.endswith(("packages", "bindings", "wheels")):
                    self.assertIn("github.ref_type != 'tag' && ", line)
            for block in re.split(r"^  [a-z][a-z-]+:$", text, flags=re.M):
                if "scripts/ci-rust-volume.sh " not in block and "*builder-volume" not in block:
                    continue
                if "setup-rust-toolchain@" in block:
                    self.assertLess(block.index("scripts/ci-rust-volume.sh "), block.index("setup-rust-toolchain@"))
                for step in block.split("\n      - "):
                    if "scripts/ci-rust-volume.sh " in step:
                        self.assertIn("runner.os == 'Linux' && runner.arch == 'X64'", step)
                        self.assertIn("runner.environment == 'self-hosted'", step)
                        self.assertIn("startsWith(vars.SPARKLES_RUNNER_LARGE, 'namespace-profile-')", step)
                    if re.search("uses: (Swatinem/rust-cache|actions/cache/(restore|save))@", step):
                        self.assertIn(HOSTED, step, name)
        ci = (WORKFLOWS / "ci.yml").read_text()
        self.assertEqual(ci.count("vars.SPARKLES_RUNNER"), 2)
        self.assertIn('tools=$SPARKLES_NVME/nextest/$NEXTEST_VERSION', ci)
        self.assertIn("steps.nextest.outputs.warm != 'true'", ci)
        server = (WORKFLOWS / "server-artifacts.yml").read_text()
        self.assertIn("&& '--volume /cache:/cache' || ''", server)
        self.assertEqual(server.count("runs-on: *builder-runner"), 2)
        self.assertLess(server.index("*builder-volume"), server.index("*builder-rust"))

    def test_no_mount_leaves_the_environment_alone(self):
        self.assertEqual(self.setup_volume("ci", mounted=False), ({}, []))

    def setup_volume(self, scope, mounted=True):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, command in (("mountpoint", "exit 0" if mounted else "exit 1"),
                                  ("sudo", 'echo "$*" >> calls')):
                tool = root / name
                tool.write_text("#!/bin/sh\n" + command + "\n")
                tool.chmod(0o755)
            for path in ("env", "path", "calls"):
                (root / path).touch()
            env = dict(os.environ, NSC_CACHE_PATH=directory, PATH=f"{directory}:{os.environ['PATH']}",
                       GITHUB_ENV=str(root / "env"), GITHUB_PATH=str(root / "path"))
            subprocess.run(["bash", ROOT / "scripts/ci-rust-volume.sh", scope], cwd=root, env=env,
                           check=True, capture_output=True, timeout=10)
            values = dict(line.split("=", 1) for line in (root / "env").read_text().splitlines())
            calls = [line for line in (root / "calls").read_text().splitlines() if line.startswith("mount ")]
            return values, calls

    def test_host_targets_and_toolchains_share_only_their_job_volume(self):
        for scope in ("ci", "jvm", "node", "client-server", "server-gnu"):
            values, calls = self.setup_volume(scope)
            base = values["SPARKLES_NVME"]
            self.assertTrue(base.endswith(f"/sparkles-{scope}"))
            for var, leaf in (("RUSTUP_HOME", "rustup"), ("CARGO_HOME", "cargo"), ("MBX_CACHE_DIR", "mbx")):
                self.assertEqual(values[var], f"{base}/{leaf}")
            self.assertEqual(calls, [] if scope == "server-gnu" else [f"mount --bind {base}/target target"])

    def test_container_scopes_keep_their_own_tools(self):
        for scope in ("server-musl", "node-musl", "python-manylinux", "python-musllinux"):
            values, calls = self.setup_volume(scope)
            base = values["SPARKLES_NVME"]
            self.assertNotIn("CARGO_HOME", values)
            if scope.startswith("python"):
                self.assertEqual(calls, [f"mount --bind {base}/wheel .cache", f"mount --bind {base}/target target"])
                self.assertEqual(values["RUSTUP_HOME"], f"{base}/rustup")
            elif scope == "node-musl":
                self.assertEqual(calls, [f"mount --bind {base}/target target"])
            else:
                self.assertEqual(calls, [])

    def test_container_targets_resolve_under_the_mounted_checkout(self):
        # Maturin mounts GITHUB_WORKSPACE at its host path. Alpine uses /work.
        action = (ROOT / ".github/actions/linux-release/action.yml").read_text()
        self.assertIn('-v "$PWD:/work" -w /work', action)
        node = (ROOT / "scripts/node-native.sh").read_text()
        wheel = (WORKFLOWS / "python-wheels.yml").read_text().split("name: Build the wheel\n", 1)[1]
        for scope, workdir, command in (("node-musl", "/work", node),
                                        ("python-manylinux", "/workspace", wheel),
                                        ("python-musllinux", "/workspace", wheel)):
            values, calls = self.setup_volume(scope)
            target = re.search(r"--target-dir ([\w./-]+)", command).group(1)
            mounts = {Path(workdir, dest): src for _, _, src, dest in map(str.split, calls)}
            self.assertEqual(mounts[Path(workdir, target)], f"{values['SPARKLES_NVME']}/target")
            self.assertTrue(values["SPARKLES_NVME"].endswith(f"/sparkles-{scope}"))

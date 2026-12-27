"""Exercise mise's actual key builder without running any builds."""
import git_isolation  # noqa: F401
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

CONFIG = (Path(__file__).resolve().parents[2] / "mise.toml").read_text()
MISE = tomllib.loads(CONFIG)


class CachePolicy(unittest.TestCase):
    def test_unbounded_checks_and_partial_builds_are_never_replayed(self):
        default = MISE["task_config"]["cache"]
        self.assertFalse(default["enabled"])
        for name, task in MISE["tasks"].items():
            if isinstance(task, dict):
                self.assertFalse(task.get("cache", default)["enabled"], name)
                # A partial output can still trigger a timestamp skip.
                self.assertFalse(task.get("outputs"), name)


@unittest.skipUnless(shutil.which("mise"), "needs mise to explain cache keys")
class CacheKeys(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        # Disabled tasks have no explain output. Enable replay only in a dry-run
        # copy with deterministic probes, no network and a tiny source tree.
        (self.root / "mise.toml").write_text(CONFIG.replace("enabled = false", "enabled = true"))
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MISE_")}
        self.env.update(MISE_TRUSTED_CONFIG_PATHS=directory.name, MISE_CACHE_DIR=str(self.root / "cache"),
                        MISE_GLOBAL_CONFIG_FILE=str(self.root / "global.toml"))
        (self.root / "global.toml").touch()
        for name in ("rustc", "mbx", "mbx-policy-key.py"):
            path = self.root / "scripts" / name
            path.parent.mkdir(exist_ok=True)
            path.write_text("#!/bin/sh\necho fixture\n")
            path.chmod(0o755)

    def test_node_graph_builds_only_the_required_products(self):
        (self.root / "mise.toml").write_text(CONFIG)
        for folder in ("js", "ui"):
            (self.root / folder).mkdir()
        for suite, server, addon in [
            (":common", 0, 0), (":client", 1, 0), (":engine", 0, 1), ("", 1, 1),
        ]:
            with self.subTest(suite=suite):
                run = subprocess.run(["mise", "run", "--skip-tools", "--dry-run", "node:test" + suite],
                                     cwd=self.root, env=self.env, text=True, capture_output=True, timeout=30)
                self.assertEqual(run.returncode, 0, run.stderr)
                commands = run.stdout + run.stderr
                self.assertEqual(commands.count("pnpm --dir js/common build"), 1)
                self.assertEqual(commands.count("sparkles-server"), server)
                self.assertEqual(commands.count("scripts/node-native.sh"), addon)

    def key(self, name):
        result = subprocess.run(
            ["mise", "run", "--skip-tools", "--skip-deps", "--dry-run", "--task-cache-explain-json", name],
            cwd=self.root, env=self.env, text=True, capture_output=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        data, = [json.loads(line) for line in (result.stdout + result.stderr).splitlines()
                 if line.startswith("{")]
        self.assertEqual(data["task"], name)
        self.assertGreaterEqual(data["command_input_count"], 3)
        return data["cache_key"]

    def test_ambient_inputs_invalidate_verdicts(self):
        # usage flags with env defaults alone do not change keys on mise 2026.10.17.
        for task, variable in [
            ("jvm:test", "JVM_PROFILE"), ("node:test:engine", "NODE_PROFILE"),
            ("py:test", "PY_PROFILE"), ("py:test", "SPARKLES_PY_OLDEST"),
            ("py:test", "SPARKLES_TEST_NETWORK"), ("clippy", "CARGO_PROFILE_DEV_LTO"),
            ("test", "SPARKLES_TEST_NETWORK"),
        ]:
            with self.subTest(task=task, variable=variable):
                self.env[variable] = "a"
                before = self.key(task)
                self.assertEqual(before, self.key(task))
                self.env[variable] = "b"
                self.assertNotEqual(before, self.key(task))

    def test_root_relative_sources(self):
        for task, source in [
            ("website:check", "website/src/pages/index.astro"),
            ("website:check", "website/pnpm-workspace.yaml"),
            ("website:check", "docs/guides/example.md"), ("ui:test", "testsuite/read-receipt/v1.json"),
            ("jvm:test", "scripts/jvm-native.sh"), ("jvm:test", "testsuite/jena-clients/Example.java"),
            ("node:test:engine", "scripts/node-native.sh"), ("node:test:client", "docs/openapi.json"),
            ("py:test", "testsuite/consolidation/results.json"), ("clippy", "clippy.toml"),
        ]:
            with self.subTest(task=task, source=source):
                path = self.root / source
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text("before")
                before = self.key(task)
                path.write_text("after")
                self.assertNotEqual(before, self.key(task))

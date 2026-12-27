"""Exercise mise's actual key builder without running any builds."""
import git_isolation  # noqa: F401
import fcntl
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import tempfile
import tomllib
import unittest

from process_checks import ended

ROOT = Path(__file__).resolve().parents[2]
CONFIG = (ROOT / "mise.toml").read_text()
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

    def dry_run(self, *tasks):
        (self.root / "mise.toml").write_text(CONFIG)
        for folder in ("js", "ui"):
            (self.root / folder).mkdir(exist_ok=True)
        run = subprocess.run(["mise", "run", "--skip-tools", "--dry-run", *tasks],
                             cwd=self.root, env=self.env, text=True, capture_output=True, timeout=30)
        self.assertEqual(run.returncode, 0, run.stderr)
        return run.stdout + run.stderr

    def test_node_graph_builds_only_the_required_products(self):
        for tasks, server, addon in [
            (["node:test:common"], 0, 0), (["node:test:client"], 1, 0), (["node:test:engine"], 0, 1),
            (["node:test"], 1, 1), (["node:build", ":::", "node:test"], 1, 1),
        ]:
            with self.subTest(tasks=tasks):
                commands = self.dry_run(*tasks)
                self.assertEqual(commands.count("pnpm --dir js/common build"), 1)
                self.assertEqual(commands.count("sparkles-server"), server)
                self.assertEqual(commands.count("scripts/node-native.sh"), addon)

    def test_ui_build_refreshes_an_existing_formatter_once(self):
        wasm = self.root / "ui/src/lib/wasm/sparkles_fmt_wasm_bg.wasm"
        wasm.parent.mkdir(parents=True)
        for warm in (False, True):
            if warm:
                wasm.touch()
            for task, expected in [("ui:build", int(warm)), ("ui:e2e", 1)]:
                with self.subTest(warm=warm, task=task):
                    commands = self.dry_run(task)
                    self.assertNotIn("mise run ui:wasm", commands)
                    self.assertEqual(commands.count("scripts/build-fmt-wasm.sh"), expected)

    def test_cancel_premerge_stops_nested_check_and_releases_lock(self):
        shutil.copy2(ROOT / "scripts/premerge.sh", self.root / "scripts")
        (self.root / "scripts/mbx").write_text('#!/bin/sh\nshift 2\nexec "$@"\n')
        graph = CONFIG[CONFIG.index("[tasks.premerge]"):CONFIG.index('[tasks."nix:pins"]')]
        ready = self.root / "ready"
        os.mkfifo(ready)
        # Exercise both a normal leaf and one which survives the initial TERM.
        for sig, setup in [(signal.SIGTERM, ""), (signal.SIGINT, 'trap "" TERM; ')]:
            with self.subTest(signal=sig), open(ready, "r+b", buffering=0) as pipe:
                (self.root / "mise.toml").write_text(graph + f"""
[tasks."api:parity"]
run = '{setup}echo $$ > ready && exec sleep 60'
""")
                proc = subprocess.Popen(["bash", "scripts/premerge.sh", "py-parity"], cwd=self.root, env=self.env)
                leaf = None
                try:
                    self.assertTrue(select.select([pipe], [], [], 15)[0], "check never started")
                    leaf = int(pipe.readline())
                    with (self.root / ".artifacts/premerge.lock").open() as lock:
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        proc.send_signal(sig)
                        self.assertEqual(proc.wait(timeout=10), 128 + sig)
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    self.assertTrue(ended(leaf, seconds=0), "nested check outlived the supervisor")
                finally:
                    if leaf and not ended(leaf, seconds=0):
                        os.kill(leaf, signal.SIGKILL)
                    if proc.poll() is None:
                        proc.kill()
                    proc.wait(timeout=10)

    def key(self, name, *args):
        result = subprocess.run(
            ["mise", "run", "--skip-tools", "--skip-deps", "--dry-run", "--task-cache-explain-json", name, *args],
            cwd=self.root, env=self.env, text=True, capture_output=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        data, = [json.loads(line) for line in (result.stdout + result.stderr).splitlines()
                 if line.startswith("{")]
        self.assertEqual(data["task"], name)
        self.assertGreaterEqual(data["command_input_count"], 3)
        return data["cache_key"]

    def test_feature_flag_changes_the_ci_key(self):
        # The real aggregate is uncached. Give it a fixed source in the probe
        # so mise will compute a key for both invocations.
        config = self.root / "mise.toml"
        config.write_text(config.read_text().replace(
            "[tasks.ci]", '[tasks.ci]\nsources = ["scripts/mbx"]\noutputs = []',
        ))
        self.assertNotEqual(self.key("ci"), self.key("ci", "--exhaustive-features"))

    def test_ambient_inputs_invalidate_verdicts(self):
        # usage flags with env defaults alone do not change keys on mise 2026.10.17.
        for task, variable in [
            ("jvm:test", "JVM_PROFILE"), ("node:test:engine", "NODE_PROFILE"),
            ("node:native", "NODE_PROFILE"),
            ("py:test", "PY_PROFILE"), ("py:test", "SPARKLES_PY_OLDEST"),
            ("py:test", "SPARKLES_TEST_NETWORK"), ("clippy", "CARGO_PROFILE_DEV_LTO"),
            ("test", "SPARKLES_TEST_NETWORK"), ("test", "SPARKLES_TEST_EXCLUDE_GROUP"),
            ("clippy", "CARGO_FEATURES"), ("test:features", "RUSTFLAGS"),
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
            ("node:native", "scripts/node-native.sh"), ("node:test:engine", "scripts/node-native.sh"),
            ("node:test:client", "docs/openapi.json"),
            ("py:test", "testsuite/consolidation/results.json"), ("clippy", "clippy.toml"),
        ]:
            with self.subTest(task=task, source=source):
                path = self.root / source
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text("before")
                before = self.key(task)
                path.write_text("after")
                self.assertNotEqual(before, self.key(task))

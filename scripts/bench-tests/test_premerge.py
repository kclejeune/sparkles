"""Run the premerge graph with a fake lease and no compiler or package installs."""
import git_isolation  # noqa: F401
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
CONFIG = (ROOT / "mise.toml").read_text()
TASKS = tomllib.loads(CONFIG)["tasks"]


@unittest.skipUnless(shutil.which("mise"), "needs mise to run the graph")
class Premerge(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "scripts").mkdir()
        for script in ("premerge.sh", "mise-args.py"):
            shutil.copy2(ROOT / "scripts" / script, self.root / "scripts" / script)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MISE_")}
        self.env.update(MISE_TRUSTED_CONFIG_PATHS=directory.name, MISE_CACHE_DIR=str(self.root / "cache"),
                        MISE_GLOBAL_CONFIG_FILE=str(self.root / "global.toml"),
                        PATH=str(self.root / "scripts") + os.pathsep + self.env["PATH"])
        (self.root / "global.toml").touch()
        mbx = self.root / "scripts/mbx"
        mbx.write_text("""#!/bin/sh
[ "$1 $2" = 'sparkles-task --' ] || exit 12
shift 2
export LEASED=yes
exec "$@"
""")
        mbx.chmod(0o755)
        self.graph = CONFIG[CONFIG.index("[tasks.premerge]"):CONFIG.index('[tasks."nix:pins"]')]
        self.out = self.root / ".artifacts/premerge"

    def invoke(self, tasks, *args):
        (self.root / "mise.toml").write_text(self.graph + tasks)
        return subprocess.run(["mise", "run", "premerge", *args], cwd=self.root, env=self.env,
                              text=True, capture_output=True, timeout=30)

    def test_all_checks_run_leased_and_keep_separate_logs(self):
        leaves = TASKS["_premerge:checks"]["depends"]
        self.assertEqual(len(set(leaves)), 10)
        config = ""
        for leaf in leaves:
            name, task = TASKS[leaf]["run"].split()[-2:]
            self.assertIn(task, TASKS)
            self.assertEqual(leaf, "_premerge:" + name)
            config += f"""[tasks."{task}"]
run = 'test "$LEASED" = yes && echo checked-{name}'
"""
        result = self.invoke(config)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for leaf in leaves:
            name = leaf.split(":")[1]
            self.assertIn("checked-" + name, (self.out / f"{name}.log").read_text())

    def test_failed_install_blocks_consumer_and_independent_check_still_runs(self):
        self.out.mkdir(parents=True)
        (self.out / "state").mkdir()
        (self.out / "state/client-ts").write_text("stale")
        result = self.invoke("""
[tasks."node:install"]
run = "echo broken-install && exit 12"
[tasks."node:client:check"]
depends = ["node:install"]
run = "touch stale-consumer"
[tasks."api:parity"]
run = "echo independent"
""", "--jobs", "1", "client-ts", "py-parity")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertFalse((self.root / "stale-consumer").exists())
        self.assertIn("broken-install", (self.out / "client-ts.log").read_text())
        self.assertIn("independent", (self.out / "py-parity.log").read_text())
        self.assertIn("node:client:gen", result.stdout)
        self.assertIn("premerge failed: client-ts", result.stdout)

    def test_missing_receipt_fails_even_when_mise_returns_success(self):
        self.graph = self.graph.replace("scripts/premerge.sh --record py-parity api:parity", "true")
        result = self.invoke("", "py-parity")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("check did not run", result.stdout)

    def test_fix_finishes_in_order_before_subset(self):
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        tasks = ["node:client:gen", "client:types", "py:lock", "node:lock", "jvm:lock", "licenses", "api:parity"]
        result = self.invoke("".join(f'[tasks."{t}"]\nrun = "echo {t} >> order"\n' for t in tasks),
                             "--fix", "py-parity")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.root / "order").read_text().splitlines(), tasks)
        (self.root / "order").unlink()
        result = self.invoke("".join(f'[tasks."{t}"]\nrun = "echo {t} >> order"\n' for t in tasks)
                             .replace("echo py:lock >> order", "exit 12"), "--fix", "py-parity")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("fix: py:lock failed", result.stdout)
        self.assertNotIn("api:parity", (self.root / "order").read_text())

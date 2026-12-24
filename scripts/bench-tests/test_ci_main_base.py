"""The base of a CI run on main when newer pushes replace queued runs."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ci_main_base", ROOT / "scripts/ci-main-base.py")
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)

DONE = {"Changes": "success", "Checks": "success"}


def fake_api(runs):
    """RUNS are (number, sha, conclusion, jobs), as GitHub lists them."""
    def api(path):
        if "/workflows/ci.yml/runs?" in path:
            assert "branch=main&event=push&status=completed" in path
            return {"workflow_runs": [{"id": n, "run_number": n, "head_sha": sha, "conclusion": end}
                                      for n, sha, end, _ in runs]}
        number = int(re.search(r"/runs/(\d+)/jobs", path)[1])
        jobs = next(jobs for n, _, _, jobs in runs if n == number)
        return {"jobs": [{"name": k, "conclusion": v} for k, v in jobs.items()]}
    return api


class FindBase(unittest.TestCase):
    def find(self, runs, number=9):
        return base.find_base(fake_api(runs), "o/r", number)

    def test_a_replaced_run_is_not_the_base(self):
        self.assertEqual(self.find([(8, "b", "cancelled", {}), (7, "a", "success", DONE)]), "a")

    def test_the_newest_earlier_run_that_ran_the_checks_is_the_base(self):
        self.assertEqual(self.find([(6, "a", "success", DONE), (8, "c", "failure", DONE), (7, "b", "success", DONE)]), "c")
        self.assertEqual(self.find([(8, "c", "failure", {**DONE, "Checks": "failure"}), (7, "b", "success", DONE)]), "c")

    def test_a_run_that_stopped_before_the_checks_is_not_the_base(self):
        for jobs in ({"Changes": "failure", "Checks": "skipped"}, {"Changes": "success", "Checks": "cancelled"}, {}):
            with self.subTest(jobs=jobs):
                self.assertEqual(self.find([(8, "b", "failure", jobs), (7, "a", "success", DONE)]), "a")

    def test_a_rerun_ignores_itself_and_later_runs(self):
        self.assertEqual(self.find([(9, "c", "success", DONE), (8, "b", "success", DONE), (7, "a", "success", DONE)], 8), "a")

    def test_no_earlier_run_gives_no_base(self):
        self.assertEqual(self.find([(8, "b", "cancelled", {})]), "")


class ReplacedPush(unittest.TestCase):
    """A runs, B changes Rust and the API inventory and is replaced, and C changes only the README."""

    def test_the_run_of_the_last_push_sees_the_replaced_changes(self):
        tmp = tempfile.TemporaryDirectory(); self.addCleanup(tmp.cleanup)

        def git(*args):
            return subprocess.check_output(["git", "-C", tmp.name, "-c", "commit.gpgsign=false", "-c", "user.name=t",
                                            "-c", "user.email=t@example.invalid", *args], text=True).strip()

        def push(*names):
            for name in names:
                path = Path(tmp.name, name); path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(path.read_text() + "x" if path.exists() else "x")
            git("add", "-A"); git("commit", "-q", "-m", names[0])
            return git("rev-parse", "HEAD")

        git("init", "-q")
        a = push("README.md")
        b = push("crates/x/src/lib.rs", "docs/api-compatibility.toml")
        c = push("README.md")
        found = base.find_base(fake_api([(2, b, "cancelled", {}), (1, a, "success", DONE)]), "o/r", 3)
        changed = git("diff", "--name-only", found, c).splitlines()
        self.assertIn("crates/x/src/lib.rs", changed)
        self.assertIn("docs/api-compatibility.toml", changed)
        # The commit before the push, which the workflow used, hides both.
        self.assertEqual(git("diff", "--name-only", b, c), "README.md")


class Workflow(unittest.TestCase):
    def setUp(self):
        self.text = (ROOT / ".github/workflows/ci.yml").read_text()

    def test_the_rust_filter_and_the_api_check_use_the_base(self):
        changes, checks = self.text.split("\n  changes:\n", 1)[1].split("\n  checks:\n", 1)
        checks = checks.split("\n  clippy:\n", 1)[0]
        self.assertIn("scripts/ci-main-base.py", changes)
        self.assertIn("actions: read", changes)
        self.assertIn("base: ${{ steps.base.outputs.base }}", changes.split("dorny/paths-filter", 1)[1])
        self.assertIn("github.event_name == 'push' && steps.base.outputs.base == ''", changes)
        self.assertIn("needs: changes", checks)
        self.assertIn("API_BASE_REF: ${{ github.event.pull_request.base.sha || needs.changes.outputs.base || github.event.before }}", checks)

    def test_a_manual_run_on_main_does_not_replace_a_queued_push(self):
        # It compares no API inventory, so it must not stand in for a push.
        group = re.search(r"^concurrency:\n  group: (.*)$", self.text, re.M)[1]
        self.assertIn("github.ref == 'refs/heads/main' && github.event_name == 'workflow_dispatch' && github.run_id || 'latest'", group)


if __name__ == "__main__":
    unittest.main()

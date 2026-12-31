"""The base of a CI run on main when newer pushes replace queued runs."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ci_main_base", ROOT / "scripts/ci-main-base.py")
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


def jobs(changes="success", checks="success", api="success"):
    return [{"name": "Changes", "conclusion": changes},
            {"name": "Checks", "conclusion": checks, "steps": [{"name": base.API_STEP, "conclusion": api}]}]


def rust_jobs(rust="success", clippy="success"):
    return jobs() + [{"name": "Rust (linux-amd64)", "conclusion": rust},
                     {"name": "Clippy (linux-amd64)", "conclusion": clippy}]


def fake_api(runs, history=(), branch=()):
    """RUNS are (number, sha, conclusion, jobs), served newest first in pages as GitHub does.
    HISTORY lists the commits of main, oldest first, and BRANCH those of a branch from its tip."""
    listed = sorted(runs, reverse=True, key=lambda r: r[0])

    def api(path):
        if "/compare/" in path:
            old, new = path.split("/compare/")[1].split("?")[0].split("...")
            line = [*history, *branch]
            old, new = (history[-1] if c == "main" else c for c in (old, new))
            if old not in line or new not in line:
                return {"status": "diverged"}
            distance = line.index(new) - line.index(old)
            return {"status": "ahead" if distance > 0 else "behind" if distance else "identical"}
        if "/workflows/ci.yml/runs?" in path:
            assert "branch=main&event=push&status=completed" in path
            size, page = (int(re.search(rf"\b{k}=(\d+)", path)[1]) for k in ("per_page", "page"))
            return {"workflow_runs": [{"id": n, "run_number": n, "head_sha": sha, "conclusion": end}
                                      for n, sha, end, _ in listed[(page - 1) * size:page * size]]}
        number = int(re.search(r"/runs/(\d+)/jobs", path)[1])
        return {"jobs": next(j for n, _, _, j in runs if n == number)}
    return api


class FindBase(unittest.TestCase):
    def find(self, runs, number=9, accepted="", history=(), head="head", branch=()):
        return base.find_base(fake_api(runs, [*history, "head"], branch), "o/r", number, head, accepted)

    def test_a_replaced_run_is_not_the_base(self):
        self.assertEqual(self.find([(8, "b", "cancelled", []), (7, "a", "success", jobs())]), ("a", False))

    def test_a_failure_outside_the_api_check_keeps_the_run_as_a_base(self):
        for failed in (jobs(), jobs(checks="failure")):
            with self.subTest(jobs=failed):
                self.assertEqual(self.find([(8, "b", "failure", failed), (7, "a", "success", jobs())]), ("b", False))

    def test_a_rejected_inventory_never_becomes_the_base(self):
        # B fails the inventory check, and C changes only the README and fails it too.
        rejected = jobs(checks="failure", api="failure")
        runs = [(6, "a", "success", jobs()), (7, "b", "failure", rejected), (8, "c", "failure", rejected)]
        self.assertEqual(self.find(runs), ("a", False))

    def test_a_run_that_stopped_before_the_api_check_is_not_the_base(self):
        for stopped in (jobs("failure", "skipped", None), jobs(checks="cancelled", api="cancelled"),
                        jobs(checks="failure", api="skipped"), jobs()[:1], []):
            with self.subTest(jobs=stopped):
                self.assertEqual(self.find([(8, "b", "failure", stopped), (7, "a", "success", jobs())]), ("a", False))

    def test_a_rerun_ignores_itself_and_later_runs(self):
        self.assertEqual(self.find([(n, s, "success", jobs()) for n, s in ((9, "c"), (8, "b"), (7, "a"))], 8), ("a", False))

    def test_the_search_reads_every_page(self):
        replaced = [(n, f"r{n}", "cancelled", []) for n in range(2, 2 + 2 * base.PER_PAGE)]
        self.assertEqual(self.find([(1, "a", "success", jobs()), *replaced], 999), ("a", False))
        self.assertEqual(self.find(replaced, 999), ("", False))

    def test_an_accepted_commit_serves_until_a_newer_run_passes(self):
        rejected = jobs(checks="failure", api="failure")
        runs = [(5, "a", "success", jobs()), (6, "release", "failure", rejected)]
        history = ("a", "release", "c")
        self.assertEqual(self.find(runs, history=history), ("a", False))
        self.assertEqual(self.find(runs, accepted="release", history=history), ("release", True))
        self.assertEqual(self.find([*runs, (7, "c", "cancelled", [])], accepted="release", history=history), ("release", True))
        self.assertEqual(self.find([*runs, (7, "c", "success", jobs())], accepted="release", history=history), ("c", False))
        self.assertEqual(self.find([], accepted="a", history=history), ("a", True))
        # A passing run of the accepted commit itself needs no acceptance.
        self.assertEqual(self.find(runs, accepted="a", history=history), ("a", False))

    def test_an_accepted_commit_needs_no_run_of_its_own(self):
        # One push carried the reviewed release commit and the tip C, whose run was rejected.
        runs = [(5, "a", "success", jobs()), (6, "c", "failure", jobs(checks="failure", api="failure"))]
        history = ("a", "release", "c")
        self.assertEqual(self.find(runs, accepted="release", history=history), ("release", True))
        # The rerun of that push compares with it too.
        self.assertEqual(self.find(runs, 6, "release", history, head="c"), ("release", True))

    def test_an_accepted_commit_that_the_head_lacks_is_ignored_or_refused(self):
        runs = [(5, "a", "success", jobs())]
        self.assertEqual(self.find(runs, accepted="later", history=("a", "b", "later"), head="b"), ("a", False))
        with self.assertRaisesRegex(SystemExit, "not in the history of main"):
            self.find(runs, accepted="elsewhere", history=("a", "b"))
        # A branch from the head is ahead of it, as a later commit of main is.
        for head in ("b", "head"):
            with self.subTest(head=head), self.assertRaisesRegex(SystemExit, "not in the history of main"):
                self.find(runs, accepted="feature", history=("a", "b"), head=head, branch=("feature",))


class RustBase(unittest.TestCase):
    def test_looks_past_skips_to_an_actual_build_but_never_uses_an_unrelated_head(self):
        a, b, c = ("a" * 40, "b" * 40, "c" * 40)
        runs = [(1, a, "success", rust_jobs()), (2, b, "success", rust_jobs("skipped", "skipped"))]
        for history, expected in [([a, b, c], a), ([b, c], ""), ([c, a, b], "")]:
            self.assertEqual(base.rust_base(fake_api(runs, history), "o/r", 3, c), expected)

    def test_uncertain_results_never_authorize_a_skip(self):
        a, b = "a" * 40, "b" * 40
        for results in (jobs(), rust_jobs("failure"), rust_jobs(clippy="skipped"),
                        rust_jobs("skipped", "skipped"), rust_jobs() + rust_jobs()):
            with self.subTest(results=results):
                api = fake_api([(1, a, "success", results)], [a, b])
                self.assertEqual(base.rust_base(api, "o/r", 2, b), "")


class Command(unittest.TestCase):
    def run_main(self, *args, answer='{"workflow_runs": [], "status": "ahead"}'):
        with tempfile.TemporaryDirectory() as tmp:
            gh = Path(tmp, "gh"); gh.write_text(f"#!/bin/sh\necho '{answer}'\n"); gh.chmod(0o755)
            return subprocess.run([sys.executable, str(ROOT / "scripts/ci-main-base.py"), "--repo", "o/r", "--run-number", "9", "--head", "b" * 40, *args],
                                  env={**os.environ, "PATH": f"{tmp}:{os.environ['PATH']}"}, capture_output=True, text=True)

    def test_missing_rust_baseline_leaves_full_build_enabled(self):
        r = self.run_main("--rust")
        self.assertEqual((r.returncode, r.stdout), (0, "rust_base=\n"))
        self.assertNotEqual(self.run_main("--rust", "--accepted", "a" * 40).returncode, 0)

    def test_no_base_fails_closed(self):
        r = self.run_main("--accepted", "")
        self.assertEqual((r.returncode, r.stdout), (1, "")); self.assertIn("CI_MAIN_ACCEPTED_BASE", r.stderr)

    def test_an_accepted_commit_is_a_full_hash_and_is_reported(self):
        self.assertEqual(self.run_main("--accepted", "a" * 40).stdout, f"base={'a' * 40}\naccepted=true\n")
        for bad in ("main", "a" * 39, "a" * 40 + "\n"):
            with self.subTest(accepted=bad):
                r = self.run_main("--accepted", bad)
                self.assertNotEqual(r.returncode, 0); self.assertEqual(r.stdout, "")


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
        green = (1, a, "success", rust_jobs())

        def selected(runs, history):
            sha = base.rust_base(fake_api(runs, history), "o/r", 3, history[-1])
            env = dict(os.environ, GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/main")
            output = subprocess.check_output([sys.executable, ROOT / "scripts/ci-select.py", sha],
                                             cwd=tmp.name, env=env, text=True)
            return dict(line.split("=") for line in output.splitlines())

        docs = push("docs/USAGE.md")
        groups = ("tests", "doctests", "clippy")
        self.assertEqual(selected([green], [a, docs]), dict.fromkeys(groups, "false"))
        b = push("crates/x/src/lib.rs", "docs/api-compatibility.toml")
        c = push("README.md")
        for end, results in [("cancelled", []), ("failure", rust_jobs("failure")),
                             ("failure", rust_jobs(clippy="failure"))]:
            runs = [green, (2, b, end, results)]
            self.assertEqual(selected(runs, [a, docs, b, c]), dict.fromkeys(groups, "true"))
            found, _ = base.find_base(fake_api(runs), "o/r", 3, c)
            self.assertEqual(found, a if end == "cancelled" else b)
        found = base.rust_base(fake_api([green, (2, b, "cancelled", [])], [a, docs, b, c]), "o/r", 3, c)
        self.assertEqual(found, a)
        changed = git("diff", "--name-only", found, c).splitlines()
        self.assertIn("crates/x/src/lib.rs", changed)
        self.assertIn("docs/api-compatibility.toml", changed)
        # The commit before the push, which the workflow used, hides both.
        self.assertEqual(git("diff", "--name-only", b, c), "README.md")


class Workflow(unittest.TestCase):
    def setUp(self):
        self.text = (ROOT / ".github/workflows/ci.yml").read_text()

    def test_ci_runs_for_main_release_tags_pull_requests_merge_groups_and_manual_runs(self):
        triggers = self.text.split("\non:\n", 1)[1].split("\npermissions:", 1)[0]
        self.assertIn("  push:\n    branches: [main]\n    tags: ['v*']\n", triggers)
        for event in ("pull_request", "merge_group", "workflow_dispatch"):
            self.assertIn(f"  {event}:\n", triggers)

    def test_all_pushes_require_the_trusted_api_base_but_only_main_uses_a_rust_base(self):
        changes, checks = self.text.split("\n  changes:\n", 1)[1].split("\n  checks:\n", 1)
        checks = checks.split("\n  clippy:\n", 1)[0]
        self.assertIn("scripts/ci-main-base.py", changes)
        self.assertIn("actions: read", changes)
        self.assertIn('--head "$GITHUB_SHA"', changes)
        self.assertIn("id: base\n        if: github.event_name == 'push'\n", changes)
        self.assertIn("base: ${{ steps.base.outputs.base }}", changes)
        self.assertIn("BASE: ${{ github.event.pull_request.base.sha || steps.rust-base.outputs.rust_base }}", changes)
        self.assertIn("if: steps.base.outcome == 'success' && github.ref == 'refs/heads/main'", changes)
        self.assertIn("scripts/ci-main-base.py --rust", changes)
        self.assertIn('if [[ $GITHUB_EVENT_NAME == push && -z "$API_BASE_REF" ]]; then', checks)
        self.assertIn('python3 scripts/api-compat.py --check-manifest --base-ref "$API_BASE_REF"', checks)
        self.assertIn("Cited doc paths", checks)
        self.assertIn('python3 scripts/ci-select.py "$BASE"', changes)
        self.assertIn("ACCEPTED: ${{ vars.CI_MAIN_ACCEPTED_BASE }}", changes)
        self.assertIn("needs: changes", checks)
        self.assertIn("API_BASE_REF: ${{ github.event.pull_request.base.sha || needs.changes.outputs.base }}", checks)
        self.assertNotIn("github.event.before", self.text)
        self.assertIn("      - name: " + base.API_STEP + "\n", checks)

    def test_tag_inventory_step_requires_and_uses_the_trusted_base(self):
        step = self.text.split("      - name: " + base.API_STEP + "\n", 1)[1].split("      - name:", 1)[0]
        command = textwrap.dedent(step.split("run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as tmp:
            for tool in ("mise", "python3"):
                path = Path(tmp, tool)
                path.write_text('#!/bin/sh\necho "$@"\n')
                path.chmod(0o755)
            sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
            env = dict(os.environ, GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/v1.2.3",
                       PATH=f"{tmp}:{os.environ['PATH']}")
            for value in ("", sha):
                r = subprocess.run(["bash", "-eo", "pipefail", "-c", command], cwd=ROOT,
                                   env=dict(env, API_BASE_REF=value), capture_output=True, text=True)
                if value:
                    self.assertEqual(r.returncode, 0, r.stderr)
                    self.assertIn(f"scripts/api-compat.py --check-manifest --base-ref {sha}", r.stdout)
                else:
                    self.assertNotEqual(r.returncode, 0)
                    self.assertIn("No trusted API base", r.stderr)

    def test_tag_release_and_manual_runs_have_independent_groups(self):
        for name in ("ci", "desktop", "advisories", "codeql", "windows-storage"):
            workflow = (ROOT / f".github/workflows/{name}.yml").read_text()
            group = re.search(r"^concurrency:\n  group: (.*)$", workflow, re.M)[1]
            with self.subTest(name=name):
                self.assertIn("github.event_name == 'workflow_dispatch'", group)
                self.assertIn("&& github.run_id || 'latest'", group)
                if name in ("ci", "desktop", "advisories"):
                    self.assertIn("github.ref_type == 'tag' ||", group)
                if name == "advisories":
                    self.assertTrue(group.startswith("advisories-${{ github.workflow }}-"))
                if name == "desktop":
                    self.assertIn("github.event_name == 'release'", group)
                    self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", workflow)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' || "
                      "github.event_name == 'merge_group' }}", self.text)

    def test_server_release_queues_every_publication(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertIn("concurrency:\n  group: server-release\n  cancel-in-progress: false\n  queue: max\n", workflow)


if __name__ == "__main__":
    unittest.main()

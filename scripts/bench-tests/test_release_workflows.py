"""Release workflow contracts and offline execution of the tag coordination step."""
import git_isolation  # noqa: F401
import fnmatch
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import textwrap
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
RELEASE = (WORKFLOWS / "release.yml").read_text()
GUARD = (WORKFLOWS / "release-guard.yml").read_text()
VERSION, FILES = runpy.run_path(str(ROOT / "scripts/bump-version.py"))["plan"](ROOT)
TAG = "v" + VERSION
NAMES = ("desktop", "python-wheels", "node-packages", "jvm-bindings")


def job(workflow, name):
    return re.split(r"^  [\w-]+:", workflow.split(f"\n  {name}:\n", 1)[1], maxsplit=1, flags=re.M)[0]


class ReleaseWorkflows(unittest.TestCase):
    def test_guard_covers_release_set_on_pr_and_push(self):
        paths = re.findall(r"^      - '([^']+)'$", GUARD, re.M)
        for path in [*FILES, "docs/api-compatibility.toml", "crates/sparkles-py/pyproject.toml",
                     "crates/sparkles-core/Cargo.toml"]:
            self.assertTrue(any(fnmatch.fnmatchcase(path, pattern) for pattern in paths), path)
        self.assertIn("pull_request:\n    paths: &metadata", GUARD)
        self.assertIn("push:\n    branches: ['**']\n    tags: ['v*']\n    paths: *metadata", GUARD)
        self.assertIn("workflow_dispatch:", GUARD)
        self.assertNotIn(": write", GUARD)
        for workflow in (GUARD, job(RELEASE, "preflight")):
            self.assertIn("deploy/kustomize/generate.sh --check", workflow)
            self.assertIn("git merge-base --is-ancestor HEAD origin/main", workflow)
            self.assertIn('scripts/bump-version.py --check --tag "$EXPECTED_TAG"', workflow)
            self.assertIn('scripts/server_preflight.py release "$EXPECTED_TAG"', workflow)

    def test_dispatch_validates_selected_version_without_publishing(self):
        script = textwrap.dedent(job(RELEASE, "preflight").split("run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "outputs"
            for tag, valid in (("", True), (TAG, True), (TAG + ".invalid", False)):
                env = dict(os.environ, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                           EXPECTED_TAG=tag, DRY_RUN="true", ENABLED="true", GITHUB_OUTPUT=str(output))
                result = subprocess.run(["bash", "-ec", script], env=env, cwd=ROOT, capture_output=True)
                self.assertEqual(result.returncode == 0, valid, result.stderr)
                self.assertFalse(output.exists())

    def test_draft_waits_for_existing_tag_runs_and_publication_stays_separate(self):
        for name in NAMES:
            self.assertIn("tags: ['v*'", (WORKFLOWS / f"{name}.yml").read_text())
        self.assertIn("uses: ./.github/workflows/server-artifacts.yml", job(RELEASE, "candidates"))
        companions = job(RELEASE, "companions")
        self.assertIn("github.event_name == 'push'", companions)
        self.assertIn("actions: read", companions)
        self.assertNotIn(": write", companions)
        self.assertIn("needs: [preflight, images, companions]", job(RELEASE, "draft"))
        self.assertIn("github.event_name == 'release'", job(RELEASE, "installed"))
        self.assertIn("!github.event.release.prerelease", job(RELEASE, "promote"))

    def test_two_macos_jobs_only(self):
        native = job((WORKFLOWS / "server-artifacts.yml").read_text(), "desktop")
        self.assertIn("target: aarch64-apple-darwin, runner: macos-15", native)
        self.assertIn("CARGO_BUILD_JOBS: ${{ matrix.target == 'aarch64-apple-darwin' && '2' || '1' }}", native)
        self.assertIn("CARGO_BUILD_JOBS: '2'", job((WORKFLOWS / "desktop.yml").read_text(), "bundle-macos"))


class TagRuns(unittest.TestCase):
    script = textwrap.dedent(job(RELEASE, "companions").split("run: |\n", 1)[1])

    def setUp(self):
        self.runs = [
            dict(id=i, event="push", head_sha="abc", head_branch=TAG, path=f".github/workflows/{name}.yml",
                 status="completed", conclusion="success", html_url=f"https://example.org/{name}")
            for i, name in enumerate(NAMES)
        ]

    def coordinate(self, *responses):
        with tempfile.TemporaryDirectory() as directory:
            summary = Path(directory) / "summary"
            env = dict(GITHUB_REPOSITORY="a/b", GITHUB_SHA="abc", GITHUB_REF_NAME=TAG,
                       GITHUB_STEP_SUMMARY=str(summary))
            pages = [runs if isinstance(runs, Exception) else json.dumps({"workflow_runs": runs})
                     for runs in responses]
            clock = [0]
            with patch.dict(os.environ, env), patch("time.monotonic", side_effect=lambda: sum(clock)), \
                    patch("time.sleep", side_effect=clock.append), \
                    patch("subprocess.check_output", side_effect=pages) as request:
                exec(self.script, {})
                self.assertEqual(request.call_count, len(pages))
                for name in NAMES:
                    self.assertIn(f"[{name}](https://example.org/{name}) success", summary.read_text())

    def test_waits_for_each_matching_run(self):
        pending = dict(self.runs[0], status="in_progress", conclusion=None)
        self.coordinate([], [pending, *self.runs[1:]], self.runs)

    def test_transient_api_error_retries_without_accepting_incomplete_results(self):
        self.coordinate(subprocess.TimeoutExpired("gh", 30), self.runs)
        with self.assertRaises(subprocess.CalledProcessError):
            self.coordinate(*([subprocess.CalledProcessError(1, "gh")] * 3))

    def test_wrong_ref_commit_event_or_workflow_cannot_satisfy_the_gate(self):
        for key, value in (("head_sha", "def"), ("head_branch", "main"), ("head_branch", "py-" + TAG),
                           ("event", "workflow_dispatch"), ("path", ".github/workflows/other.yml")):
            with self.subTest(key=key), self.assertRaises(SystemExit):
                partial = [dict(self.runs[0], **{key: value}), *self.runs[1:]]
                self.coordinate(*([partial] * 6))

    def test_failed_cancelled_and_skipped_runs_block_draft_even_with_an_older_success(self):
        for conclusion in ("failure", "cancelled", "skipped"):
            with self.subTest(conclusion=conclusion), self.assertRaises(SystemExit):
                self.coordinate([dict(self.runs[0], id=100, conclusion=conclusion), *self.runs])

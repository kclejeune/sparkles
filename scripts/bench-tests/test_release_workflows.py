"""Release workflow contracts and offline execution of the package dispatch step."""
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
# These registries accept a trusted publisher only from its own workflow.
PUBLISHERS = ("python-wheels", "node-packages")
RETRY_TAGS = {"desktop": [], "python-wheels": ["py-v*"], "node-packages": ["node-v*"], "jvm-bindings": ["jvm-v*"]}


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

    def test_release_calls_each_workflow_once_for_a_tag(self):
        for name in NAMES:
            with self.subTest(name=name):
                text = (WORKFLOWS / f"{name}.yml").read_text()
                triggers = text.split("\non:\n", 1)[1].split("\njobs:\n", 1)[0]
                self.assertIn("  workflow_call:\n    inputs:\n      github-hosted:\n", triggers)
                self.assertIn("  workflow_dispatch:\n    inputs:\n", triggers)
                self.assertIn("  pull_request:\n    paths:", triggers)
                # A second run for the same tag would rebuild and republish.
                tags = re.findall(r"^    tags: \[(.*)\]$", triggers, re.M)
                self.assertEqual([tag.strip("'\"") for tag in tags], RETRY_TAGS[name])
                caller = job(RELEASE, name)
                self.assertIn(f"uses: ./.github/workflows/{name}.yml", caller)
                self.assertEqual(RELEASE.count(f"uses: ./.github/workflows/{name}.yml"), 1)
                self.assertIn("if: github.event_name == 'push'\n", caller)
                self.assertRegex(caller, r"needs: \[?preflight\b")
                self.assertNotIn("secrets: inherit", caller)
        self.assertIn("release:\n    types: [published]", (WORKFLOWS / "desktop.yml").read_text())
        self.assertIn("uses: ./.github/workflows/server-artifacts.yml", job(RELEASE, "candidates"))

    def test_callers_grant_the_permissions_that_called_jobs_declare(self):
        # GitHub rejects the whole run when a nested job asks for more than its caller has.
        def grants(block):
            found = re.search(r"(?m)^    permissions:(?: [&*][\w-]+)?(?: \{(.*)\})?\n((?:      .*\n)*)", block)
            return set(re.findall(r"([\w-]+): (read|write)", (found[1] or "") + found[2])) if found else set()

        shared = grants(job(RELEASE, "python-wheels"))
        for name in ("node-packages", "jvm-bindings"):
            self.assertIn("permissions: *package-permissions\n", job(RELEASE, name))
        for name in NAMES:
            granted = grants(job(RELEASE, name)) or shared
            called = (WORKFLOWS / f"{name}.yml").read_text()
            self.assertIn("\npermissions:\n  contents: read\n", called)
            jobs = re.findall(r"(?ms)^  [\w-]+:\n(.*?)(?=^  \S|\Z)", called.split("\njobs:\n")[1])
            for scope, level in set().union(*map(grants, jobs)):
                with self.subTest(name=name, scope=scope, level=level):
                    self.assertTrue({(scope, level), (scope, "write")} & granted)

    def test_called_workflows_share_one_scan_and_keep_artifact_names_apart(self):
        # Another scan in the run would clash on its concurrency group and report name.
        self.assertEqual(RELEASE.count("uses: ./.github/workflows/advisories.yml"), 1)
        jvm = job(RELEASE, "jvm-bindings")
        self.assertIn("needs: [preflight, advisories]\n", jvm)
        self.assertIn("dependencies-scanned: true", jvm)
        called = (WORKFLOWS / "jvm-bindings.yml").read_text()
        self.assertIn("&& !inputs.dependencies-scanned\n", job(called, "advisories"))
        self.assertIn("&& !inputs.dependencies-scanned &&", job(called, "publish"))
        staging = job(called, "publish-release")
        self.assertIn("needs: [staged, compatibility]\n    if: inputs.dependencies-scanned && ", staging)
        self.assertIn("environment: maven", staging)
        self.assertIn("steps: *publish-steps", staging)
        secrets = re.findall(r"^      (MAVEN_\w+): \{required: true\}$", called, re.M)
        self.assertEqual(re.findall(r"^      (MAVEN_\w+): \$\{\{ secrets\.\1 \}\}$", jvm, re.M), secrets)
        self.assertEqual(set(re.findall(r"secrets\.(MAVEN_\w+)", called)), set(secrets))
        owners = {}
        for name in (*NAMES, "server-artifacts", "advisories"):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            for step in re.findall(r"actions/upload-artifact@.*?(?=\n      - |\n  \S|\Z)", text, re.S):
                artifact = re.search(r"\bname: ([^,}\n]+)", step)[1].split("$")[0]
                self.assertEqual(owners.setdefault(artifact, name), name, artifact)
        # npm collection downloads node-*, so no other workflow may use that prefix.
        for prefix, owner in (("node-", "node-packages"), ("wheels-", "python-wheels"),
                              ("sparkles-desktop-", "desktop"), ("jvm-native-", "jvm-bindings")):
            self.assertEqual({name for artifact, name in owners.items() if artifact.startswith(prefix)}, {owner})

    def test_trusted_publishers_upload_only_from_their_own_top_level_run(self):
        for name in ("python-wheels", "node-packages"):
            with self.subTest(name=name):
                text = (WORKFLOWS / f"{name}.yml").read_text()
                own = f"contains(github.workflow_ref, '/{name}.yml@')"
                for gated in ("advisories", "publish"):
                    self.assertRegex(job(text, gated), rf"(?m)^    if: .* && {re.escape(own)}")
                attest = job(text, "attest")
                self.assertIn(f"&& !{own}\n", attest)
                self.assertNotIn("environment:", attest)
                self.assertNotIn("secrets.", attest)
                self.assertIn("github.event_name == 'workflow_dispatch'", job(text, "publish-from-run"))
                self.assertIn("run-name: ${{ inputs.publish_from_run_id && "
                              "format('Publish packages from run {0}', inputs.publish_from_run_id) || '' }}\n", text)

    def test_draft_waits_for_packages_and_publication_stays_separate(self):
        packages = job(RELEASE, "packages")
        self.assertIn("    needs: release-ready\n"
                      "    if: ${{ !cancelled() && needs.release-ready.result == 'success' }}\n", packages)
        self.assertEqual(re.findall(r"[\w-]+: write", packages), ["actions: write"])
        chart = job(RELEASE, "chart")
        self.assertIn("scripts/helm-smoke.sh", chart)
        self.assertNotIn(": write", chart)
        self.assertIn("needs: [preflight, images, chart, packages]", job(RELEASE, "draft"))
        self.assertIn("github.event_name == 'release'", job(RELEASE, "installed"))
        self.assertIn("!github.event.release.prerelease", job(RELEASE, "promote"))

    def test_packages_need_every_candidate_and_the_chart_check(self):
        ready = job(RELEASE, "release-ready")
        # The publishers look the job up by its ID, which a display name would replace.
        self.assertNotRegex(ready, r"(?m)^    name:")
        self.assertIn("    permissions: {}\n", ready)
        needs = re.search(r"(?m)^    needs: \[(.*)\]$", ready)[1].split(", ")
        self.assertEqual(set(needs), {"preflight", "candidates", "chart", *NAMES})
        condition = " ".join(ready.split("    if: >-\n")[1].split("    permissions:")[0].split())

        def runs(publish="true", event="push", cancelled=False, **results):
            values = {f"needs.{name}.result": results.get(name.replace("-", "_"), "success") for name in needs}
            values |= {"needs.preflight.outputs.publish": publish, "github.event_name": event}
            expression = re.sub(r"(?:needs|github)\.[\w.-]+", lambda name: repr(values[name[0]]), condition)
            expression = expression.replace("!cancelled()", str(not cancelled))
            return eval(expression.replace("&&", "and").replace("||", "or"), {"__builtins__": {}})

        self.assertTrue(runs())
        # With SERVER_PUBLISH off, the chart is skipped but the server candidates still count.
        self.assertTrue(runs(publish="", chart="skipped"))
        self.assertFalse(runs(cancelled=True))
        self.assertFalse(runs(event="workflow_dispatch"))
        for result in ("failure", "cancelled", "skipped"):
            self.assertFalse(runs(chart=result), result)
            for name in ("candidates", *NAMES):
                for off in ({}, dict(publish="", chart="skipped")):
                    with self.subTest(name=name, result=result, **off):
                        self.assertFalse(runs(**off, **{name.replace("-", "_"): result}))

    def test_two_macos_jobs_only(self):
        native = job((WORKFLOWS / "server-artifacts.yml").read_text(), "desktop")
        self.assertIn("target: aarch64-apple-darwin, runner: macos-15", native)
        self.assertIn("CARGO_BUILD_JOBS: ${{ matrix.target == 'aarch64-apple-darwin' && '2' || '1' }}", native)
        self.assertIn("CARGO_BUILD_JOBS: '2'", job((WORKFLOWS / "desktop.yml").read_text(), "bundle-macos"))


class PackageRuns(unittest.TestCase):
    script = textwrap.dedent(job(RELEASE, "packages").split("run: |\n", 1)[1])
    title = "Publish packages from run 42"

    def setUp(self):
        self.runs = {
            name: dict(id=i, event="workflow_dispatch", head_sha="abc", head_branch=TAG, display_title=self.title,
                       status="completed", conclusion="success", html_url=f"https://example.org/{name}")
            for i, name in enumerate(PUBLISHERS)
        }

    def coordinate(self, *polls, pypi="true", npm="true", jobs=None):
        """Run the step. Each poll maps a workflow to its run list, and the last one repeats.

        JOBS maps a workflow to the responses for its job list, where the last one repeats.
        """
        lists = {name: list((jobs or {}).get(name, [[("publish-from-run", "success")]])) for name in PUBLISHERS}
        enabled = [name for name, value in zip(PUBLISHERS, (pypi, npm)) if value == "true"]
        dispatched, seen = [], dict.fromkeys(PUBLISHERS, 0)

        def request(args, **kwargs):
            if listing := re.fullmatch(r"repos/a/b/actions/runs/(\d+)/jobs\?per_page=100", args[2]):
                responses = lists[PUBLISHERS[int(listing[1])]]
                response = responses.pop(0) if len(responses) > 1 else responses[0]
                if isinstance(response, Exception):
                    raise response
                return json.dumps({"jobs": [dict(name=name, conclusion=conclusion) for name, conclusion in response]})
            name = re.fullmatch(r"repos/a/b/actions/workflows/([\w-]+)\.yml/runs"
                                r"\?event=workflow_dispatch&head_sha=abc&per_page=100", args[2])[1]
            poll = polls[min(seen[name], len(polls) - 1)]
            seen[name] += 1
            if isinstance(poll, Exception):
                raise poll
            return json.dumps({"workflow_runs": poll.get(name, [])})

        with tempfile.TemporaryDirectory() as directory:
            summary = Path(directory) / "summary"
            env = dict(GITHUB_REPOSITORY="a/b", GITHUB_SHA="abc", GITHUB_REF_NAME=TAG, GITHUB_RUN_ID="42",
                       GITHUB_STEP_SUMMARY=str(summary), PYPI=pypi, NPM=npm)
            clock = [0]
            try:
                with patch.dict(os.environ, env), patch("time.monotonic", side_effect=lambda: sum(clock)), \
                        patch("time.sleep", side_effect=clock.append), \
                        patch("subprocess.check_output", side_effect=request), \
                        patch("subprocess.run", side_effect=lambda args, **kw: dispatched.append(args)):
                    exec(self.script, {})
            finally:
                self.summary = summary.read_text() if summary.exists() else ""
                self.dispatched = [args[3].removesuffix(".yml") for args in dispatched]
                for args in dispatched:
                    self.assertEqual(args[:3] + args[4:], [
                        "gh", "workflow", "run", "--repo", "a/b", "--ref", TAG, "-f", "publish_from_run_id=42"])
            for name in PUBLISHERS:
                self.assertIn(f"[{name}](https://example.org/{name}) success" if name in enabled
                              else f"{name} publication is off", summary.read_text())

    def listed(self, **overrides):
        return {name: [dict(run, **overrides)] for name, run in self.runs.items()}

    def test_dispatches_each_publisher_once_and_waits(self):
        self.coordinate({}, {}, self.listed(status="in_progress", conclusion=None), self.listed())
        self.assertEqual(self.dispatched, list(PUBLISHERS))

    def test_rerun_joins_the_runs_it_already_dispatched(self):
        self.coordinate(self.listed(status="in_progress", conclusion=None), self.listed())
        self.assertEqual(self.dispatched, [])

    def test_disabled_registries_are_not_dispatched(self):
        for pypi, npm, expected in (("true", "", ["python-wheels"]), ("", "true", ["node-packages"]), ("", "", [])):
            with self.subTest(pypi=pypi, npm=npm):
                self.coordinate({}, self.listed(), pypi=pypi, npm=npm)
                self.assertEqual(self.dispatched, expected)

    def test_transient_api_error_retries_without_dispatching_twice(self):
        self.coordinate(subprocess.TimeoutExpired("gh", 30), self.listed())
        self.assertEqual(self.dispatched, [])
        with self.assertRaises(subprocess.CalledProcessError):
            self.coordinate(subprocess.CalledProcessError(1, "gh"))
        self.assertEqual(self.dispatched, [])

    def test_other_runs_cannot_satisfy_the_gate(self):
        for key, value in (("head_sha", "def"), ("head_branch", "main"), ("event", "push"),
                           ("display_title", "Publish packages from run 41"), ("display_title", "Python wheels")):
            with self.subTest(key=key, value=value), self.assertRaises(SystemExit):
                self.coordinate(self.listed(**{key: value}))
            self.assertEqual(self.dispatched, list(PUBLISHERS))

    def test_unsuccessful_runs_block_the_draft_even_with_an_older_success(self):
        for conclusion in ("failure", "cancelled", "skipped"):
            latest = {name: [dict(run, id=100, conclusion=conclusion), run] for name, run in self.runs.items()}
            with self.subTest(conclusion=conclusion), self.assertRaises(SystemExit):
                self.coordinate(latest)

    def test_a_successful_run_without_its_publisher_blocks_the_draft(self):
        # A run concludes with success when its publisher is skipped, as after a variable is cleared.
        others = [("advisories", "skipped"), ("installed / select", "success")]
        for name in PUBLISHERS:
            for publisher in ([("publish-from-run", "skipped")], [("publish-from-run", "failure")],
                              [("publish-from-run", None)], [("publish", "success")], []):
                with self.subTest(name=name, publisher=publisher):
                    with self.assertRaisesRegex(SystemExit, "incomplete or unsuccessful"):
                        self.coordinate(self.listed(), jobs={name: [[*others, *publisher]]})
                    self.assertIn(f"[{name}](https://example.org/{name}) did not publish", self.summary)
                    self.assertEqual(self.summary.count("did not publish"), 1)
                    self.assertEqual(self.dispatched, [])

    def test_transient_job_list_error_is_retried(self):
        self.coordinate(self.listed(), jobs={"python-wheels": [
            subprocess.TimeoutExpired("gh", 30), [("publish-from-run", "success")]]})
        with self.assertRaises(subprocess.CalledProcessError):
            self.coordinate(self.listed(), jobs={"node-packages": [subprocess.CalledProcessError(1, "gh")]})

    def test_a_run_that_never_finishes_blocks_the_draft(self):
        with self.assertRaises(SystemExit):
            self.coordinate(self.listed(status="waiting", conclusion=None))


if __name__ == "__main__":
    unittest.main()

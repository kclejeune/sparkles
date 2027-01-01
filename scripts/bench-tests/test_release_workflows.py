"""Release workflow contracts."""
import git_isolation  # noqa: F401
import fnmatch
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
RELEASE = (WORKFLOWS / "release.yml").read_text()
GUARD = (WORKFLOWS / "release-guard.yml").read_text()
VERSION, FILES = runpy.run_path(str(ROOT / "scripts/bump-version.py"))["plan"](ROOT)
TAG = "v" + VERSION
NAMES = ("desktop", "python-wheels", "node-packages", "jvm-bindings")
# Each registry job of release.yml uploads the candidates of one called workflow.
PUBLISHERS = {"pypi": "python-wheels", "npm": "node-packages", "maven": "jvm-bindings"}
# PyPI and npm trust only release.yml, so a retry tag of their workflows could not publish.
RETRY_TAGS = {"desktop": [], "python-wheels": [], "node-packages": [], "jvm-bindings": ["jvm-v*"]}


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
        called = (WORKFLOWS / "jvm-bindings.yml").read_text()
        own = "contains(github.workflow_ref, '/jvm-bindings.yml@')"
        for name in ("advisories", "publish"):
            self.assertIn(f"&& {own}", job(called, name))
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

    def test_registries_are_published_by_jobs_of_this_file(self):
        # PyPI matches the file that defines the job, so a called workflow could not upload.
        permissions = {"pypi": {("contents", "read"), ("id-token", "write"), ("attestations", "read")},
                       "maven": {("contents", "read"), ("attestations", "read")}}
        permissions["npm"] = permissions["pypi"]
        for registry, workflow in PUBLISHERS.items():
            with self.subTest(registry=registry):
                publisher = job(RELEASE, registry)
                self.assertIn("    needs: release-ready\n"
                              "    if: ${{ !cancelled() && needs.release-ready.result == 'success' && "
                              f"vars.{registry.upper()}_PUBLISH == 'true' }}}}\n", publisher)
                self.assertNotRegex(publisher, r"(?m)^    uses:")
                self.assertIn("    runs-on: ubuntu-24.04\n", publisher)
                self.assertIn(f"    environment: {registry}\n", publisher)
                block = publisher.split("    permissions:\n")[1].split("    steps:\n")[0]
                self.assertEqual(set(re.findall(r"([\w-]+): (read|write)", block)), permissions[registry])
                self.assertIn(f"with: {{name: {registry}-candidates, path: dist}}", publisher)
                steps = [f"{registry} check", f"{registry}-candidates", "gh attestation verify",
                         f"/.github/workflows/{workflow}.yml", f"package_publish.py {registry} publish"]
                steps += [f"package_publish.py {registry} verify"] if registry != "maven" else []
                positions = [publisher.index(step) for step in steps]
                self.assertEqual(positions, sorted(positions))
        self.assertIn("pypa/gh-action-pypi-publish@", job(RELEASE, "pypi"))
        # npm reads the token through the registry setup, and only the publish step may see it.
        npm = job(RELEASE, "npm")
        steps = ["node-version: '24', registry-url: 'https://registry.npmjs.org'", "npm install --global npm@11.6.2",
                 "        env:\n          NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}\n"
                 "        run: python3 scripts/package_publish.py npm publish\n"]
        positions = [npm.index(step) for step in steps]
        self.assertEqual(positions, sorted(positions))
        self.assertEqual(RELEASE.count("NODE_AUTH_TOKEN"), 1)
        self.assertEqual(RELEASE.count("secrets.NPM_TOKEN"), 1)
        for registry in ("pypi", "npm"):
            installed = job(RELEASE, f"{registry}-installed")
            self.assertIn(f"needs: [preflight, {registry}]\n"
                          f"    if: ${{{{ !cancelled() && needs.{registry}.result == 'success' }}}}\n", installed)
            self.assertIn(f"uses: ./.github/workflows/package-smoke.yml\n    with:\n      registry: {registry}\n"
                          "      version: ${{ needs.preflight.outputs.version }}\n", installed)

    def test_no_dispatch_or_polling_between_workflows(self):
        for name in ("release", *NAMES):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            for bridge in ("publish_from_run_id", "publish-from-run", "gh workflow run", '"workflow", "run"',
                           "time.sleep", "run-id:", "actions/runs"):
                with self.subTest(name=name, bridge=bridge):
                    self.assertNotIn(bridge, text)
        # Only the grant to called workflows, whose cache pruning declares it, writes to Actions.
        self.assertEqual(RELEASE.count("actions: write"), 1)
        self.assertIn("actions: write", job(RELEASE, "python-wheels"))

    def evaluate(self, name, results, outputs=(), **values):
        """Evaluate the condition of a job with every need successful unless RESULTS says otherwise."""
        text = job(RELEASE, name)
        needs = re.search(r"(?m)^    needs: \[(.*)\]$", text)[1].split(", ")
        condition = " ".join(text.split("    if: >-\n")[1].split("\n    permissions:")[0]
                             .split("\n    environment:")[0].split())
        results = {need: results.get(need.replace("-", "_"), "success") for need in needs}
        known = {f"needs.{need}.result": result for need, result in results.items()} | dict(outputs)
        known["github.event_name"] = values.get("event", "push")
        condition = condition.replace("!cancelled()", str(not values.get("cancelled", False)))
        condition = re.sub(r"!contains\(needs\.\*\.result, ('\w+')\)", rf"\1 not in {list(results.values())}", condition)
        condition = re.sub(r"(?:needs|github)\.[\w.-]+", lambda match: repr(known[match[0]]), condition)
        return eval(condition.replace("&&", "and").replace("||", "or"), {"__builtins__": {}})

    def test_draft_waits_for_packages_and_publication_stays_separate(self):
        chart = job(RELEASE, "chart")
        self.assertIn("scripts/helm-smoke.sh", chart)
        self.assertNotIn(": write", chart)
        needs = re.search(r"(?m)^    needs: \[(.*)\]$", job(RELEASE, "draft"))[1].split(", ")
        self.assertEqual(set(needs), {"preflight", "release-ready", *PUBLISHERS, "pypi-installed", "npm-installed"})

        def runs(publish="true", event="push", cancelled=False, **results):
            return self.evaluate("draft", results, {"needs.preflight.outputs.publish": publish},
                                 event=event, cancelled=cancelled)

        self.assertTrue(runs())
        # A publisher is skipped when its repository variable is off.
        self.assertTrue(runs(pypi="skipped", pypi_installed="skipped", npm="skipped", npm_installed="skipped",
                             maven="skipped"))
        self.assertFalse(runs(publish=""))
        self.assertFalse(runs(event="workflow_dispatch"))
        self.assertFalse(runs(cancelled=True))
        self.assertFalse(runs(release_ready="skipped"))
        for name in needs:
            for result in ("failure", "cancelled"):
                with self.subTest(name=name, result=result):
                    self.assertFalse(runs(**{name.replace("-", "_"): result}))
        self.assertIn("github.event_name == 'release'", job(RELEASE, "installed"))
        self.assertIn("!github.event.release.prerelease", job(RELEASE, "promote"))

    def test_packages_need_every_candidate_and_the_chart_check(self):
        ready = job(RELEASE, "release-ready")
        self.assertIn("    permissions: {}\n", ready)
        needs = re.search(r"(?m)^    needs: \[(.*)\]$", ready)[1].split(", ")
        self.assertEqual(set(needs), {"preflight", "advisories", "candidates", "chart", *NAMES})

        def runs(publish="true", event="push", cancelled=False, **results):
            return self.evaluate("release-ready", results, {"needs.preflight.outputs.publish": publish},
                                 event=event, cancelled=cancelled)

        self.assertTrue(runs())
        # With SERVER_PUBLISH off, the chart is skipped but the server candidates still count.
        self.assertTrue(runs(publish="", chart="skipped"))
        self.assertFalse(runs(cancelled=True))
        self.assertFalse(runs(event="workflow_dispatch"))
        for result in ("failure", "cancelled", "skipped"):
            self.assertFalse(runs(chart=result), result)
            for name in ("advisories", "candidates", *NAMES):
                for off in ({}, dict(publish="", chart="skipped")):
                    with self.subTest(name=name, result=result, **off):
                        self.assertFalse(runs(**off, **{name.replace("-", "_"): result}))

    def test_two_macos_jobs_only(self):
        native = job((WORKFLOWS / "server-artifacts.yml").read_text(), "desktop")
        self.assertIn("target: aarch64-apple-darwin, runner: macos-15", native)
        self.assertIn("CARGO_BUILD_JOBS: ${{ matrix.target == 'aarch64-apple-darwin' && '2' || '1' }}", native)
        self.assertIn("CARGO_BUILD_JOBS: '2'", job((WORKFLOWS / "desktop.yml").read_text(), "bundle-macos"))


if __name__ == "__main__":
    unittest.main()

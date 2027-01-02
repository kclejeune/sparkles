"""Release workflow contracts."""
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


# A `v*` push through release.yml. A called workflow sees the caller's `github`
# context and only the inputs that its own `workflow_call` declares.
TAG_PUSH = {"github.event_name": "push", "github.ref_type": "tag", "github.ref": "refs/tags/" + TAG}
RUNNERS = {"vars.SPARKLES_RUNNER_LARGE": "namespace-profile-x64", "vars.SPARKLES_RUNNER_ARM_LARGE": "namespace-profile-arm",
           "vars.SPARKLES_RUNNER": "namespace-profile-small", "vars.SPARKLES_RUNNER_WINDOWS": "windows-large",
           "vars.SPARKLES_RUNNER_MACOS": "namespace-profile-mac"}
LARGE, ARM, SMALL, WINDOWS, MACOS = RUNNERS.values()
X64_HOSTED, ARM_HOSTED, WINDOWS_HOSTED = "ubuntu-24.04", "ubuntu-24.04-arm", "windows-2025"
MACOS_HOSTED = "macos-15"
# workflow, job, matrix values, configured runner, hosted default, cache scope
BUILDS = [
    ("server-artifacts", "build", {}, LARGE, X64_HOSTED, "server-gnu"),
    ("server-artifacts", "linux", {}, ARM, ARM_HOSTED, "server-musl"),
    ("server-artifacts", "linux-musl-arm", {}, ARM, ARM_HOSTED, "server-musl"),
    ("server-artifacts", "linux-musl-x64", {}, LARGE, X64_HOSTED, "server-musl"),
    ("desktop", "bundle", {"os": "ubuntu-24.04"}, LARGE, X64_HOSTED, "desktop"),
    ("python-wheels", "linux", {"target": "x86_64"}, LARGE, X64_HOSTED, "python-${{ matrix.libc }}"),
    ("python-wheels", "linux", {"target": "aarch64"}, ARM, ARM_HOSTED, "python-${{ matrix.libc }}"),
    ("python-wheels", "sdist", {}, SMALL, X64_HOSTED, "sdist"),
    ("node-packages", "native", {"platform": "linux-x64"}, LARGE, X64_HOSTED, "node"),
    ("node-packages", "native", {"platform": "linux-arm64"}, ARM, ARM_HOSTED, "node"),
    ("node-packages", "client-server", {}, LARGE, X64_HOSTED, "client-server"),
    ("node-packages", "musl", {"arch": "amd64"}, LARGE, X64_HOSTED, "node-musl"),
    ("node-packages", "musl", {"arch": "arm64"}, ARM, ARM_HOSTED, "node-musl"),
    ("jvm-bindings", "natives", {"platform": "linux-x86_64"}, LARGE, X64_HOSTED, "jvm"),
    ("jvm-bindings", "natives", {"platform": "linux-aarch64"}, ARM, ARM_HOSTED, "jvm"),
    # These two run Gradle on finished libraries and compile no Rust.
    ("jvm-bindings", "jars", {}, SMALL, X64_HOSTED, None),
    ("jvm-bindings", "compatibility", {}, SMALL, X64_HOSTED, None),
]
# The script limits a store on a Namespace volume to what the other caches leave.
VOLUME_GC = "        run: scripts/ci-volume-budget.sh collect"
# workflow, job, matrix values, cache scope
MACOS_BUILDS = [
    ("server-artifacts", "desktop", {"target": "aarch64-apple-darwin"}, "server"),
    ("desktop", "bundle-macos", {}, "desktop"),
    ("python-wheels", "desktop", {"runner": "macos-15"}, "python"),
    ("node-packages", "native", {"platform": "darwin-arm64"}, "node"),
    ("jvm-bindings", "natives", {"platform": "macos-aarch64"}, "jvm"),
]


def render(text, context):
    """Substitute the expressions of TEXT, where && and || return operands as they do in Python."""
    def value(match):
        code = re.sub(r"!(?!=)", " not ", match[1]).replace("&&", " and ").replace("||", " or ")
        code = re.sub(r"\b(?:github|inputs|vars|matrix|runner)(?:\.[\w-]+)+", lambda name: repr(context.get(name[0], "")), code)
        return str(eval(code.strip(), {"__builtins__": {}, "startsWith": str.startswith}))
    return re.sub(r"\$\{\{(.*?)\}\}", value, text)


def setting(workflow, block, key):
    """The value of KEY in a job, following a YAML alias to its anchor."""
    found = re.search(rf"^ +{key}: (.*)$", block, re.M)[1]
    if found.startswith("*"):
        found = re.search(rf"&{found[1:]} (.*)$", workflow, re.M)[1]
    return re.sub(r"^&[\w-]+ ", "", found)


class ReleaseRunners(unittest.TestCase):
    def events(self):
        dispatch = {"github.event_name": "workflow_dispatch", "github.ref_type": "branch"}
        return [
            ("release tag", TAG_PUSH, True),
            ("published release", {"github.event_name": "release", "github.ref_type": "tag"}, True),
            ("manual opt-in", dispatch | {"inputs.use_namespace_runners": True}, True),
            ("manual default", dispatch | {"inputs.use_namespace_runners": False}, False),
            ("manual release run", dispatch | {"inputs.github-hosted": True}, False),
            ("main push", {"github.event_name": "push", "github.ref_type": "branch"}, False),
            ("pull request", {"github.event_name": "pull_request", "github.ref_type": "branch"}, False),
            ("schedule", {"github.event_name": "schedule", "github.ref_type": "branch"}, False),
        ]

    def scenarios(self):
        for label, event, namespace in self.events():
            yield label, RUNNERS | event, namespace
            yield label + ", github-hosted", RUNNERS | event | {"inputs.github-hosted": True}, False
            yield label + ", no runner variables", event, False

    def test_release_builds_select_the_configured_runners(self):
        for name, build, matrix, large, hosted, _ in BUILDS:
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            runner = setting(workflow, job(workflow, build), "runs-on")
            for label, context, namespace in self.scenarios():
                with self.subTest(workflow=name, job=build, **matrix, event=label):
                    context = context | {f"matrix.{key}": value for key, value in matrix.items()}
                    self.assertEqual(render(runner, context), large if namespace else hosted)

    def test_only_manual_release_runs_force_hosted_runners(self):
        self.assertEqual(RELEASE.count("github-hosted:"), 1)
        forced = re.search(r"^    with:\n      github-hosted: (.*)$", job(RELEASE, "candidates"), re.M)[1]
        server = (WORKFLOWS / "server-artifacts.yml").read_text()
        windows = setting(server, job(server, "windows-validation"), "runs-on")
        for event, hosted in (("workflow_dispatch", True), ("push", False), ("release", False)):
            with self.subTest(event=event):
                context = RUNNERS | TAG_PUSH | {"github.event_name": event}
                self.assertEqual(render(forced, context), str(hosted))
                context["inputs.github-hosted"] = hosted
                self.assertEqual(render(windows, context), WINDOWS_HOSTED if hosted else WINDOWS)
        for name in ("server-artifacts", *NAMES):
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            inputs = re.search(r"(?m)^  workflow_call:\n((?:    .*\n)+)", workflow)[1]
            self.assertRegex(inputs, r"      github-hosted:\n        description: .*\n        type: boolean\n"
                                     r"        default: false\n", name)
            self.assertNotIn("use_namespace_runners", inputs)

    def test_release_tags_keep_the_windows_runner(self):
        for name, build, matrix in (("desktop", "bundle", {"matrix.os": "windows-latest"}),
                                    ("python-wheels", "desktop", {"matrix.runner": "windows-2025"}),
                                    ("node-packages", "native", {"matrix.platform": "win32-x64-msvc"}),
                                    ("jvm-bindings", "natives", {"matrix.platform": "windows-x86_64"}),
                                    ("server-artifacts", "windows-validation", {})):
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            runner = setting(workflow, job(workflow, build), "runs-on")
            with self.subTest(workflow=name):
                self.assertEqual(render(runner, RUNNERS | TAG_PUSH | matrix), WINDOWS)
                self.assertEqual(render(runner, TAG_PUSH | matrix), WINDOWS_HOSTED)
                self.assertEqual(render(runner, RUNNERS | TAG_PUSH | matrix | {"inputs.github-hosted": True}),
                                 WINDOWS_HOSTED)

    def macos_builds(self):
        for name, build, matrix, scope in MACOS_BUILDS:
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            block = job(workflow, build)
            runner = setting(workflow, block, "runs-on")
            if name == "server-artifacts":
                self.assertEqual(runner, "${{ matrix.runner }}")
                runner = re.search(r"target: aarch64-apple-darwin\n +runner: &macos-runner (.*)$", block, re.M)[1]
            yield name, workflow, block, runner, {f"matrix.{key}": value for key, value in matrix.items()}, scope

    def test_macos_builds_select_the_configured_runner(self):
        for name, _, _, runner, matrix, _ in self.macos_builds():
            for label, context, namespace in self.scenarios():
                with self.subTest(workflow=name, event=label):
                    self.assertEqual(render(runner, context | matrix), MACOS if namespace else MACOS_HOSTED)
            # The other runner variables do not move macOS builds.
            others = {key: value for key, value in RUNNERS.items() if value != MACOS}
            self.assertEqual(render(runner, others | TAG_PUSH | matrix), MACOS_HOSTED)
        # These jobs also build on runners that the macOS variable must not reach.
        for name, build, matrix, expected in (
                ("python-wheels", "desktop", {"matrix.runner": "windows-11-arm"}, "windows-11-arm"),
                ("node-packages", "native", {"matrix.platform": "win32-arm64-msvc"}, "windows-11-arm"),
                ("jvm-bindings", "natives", {"matrix.platform": "windows-aarch64"}, "windows-11-arm")):
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            runner = setting(workflow, job(workflow, build), "runs-on")
            self.assertEqual(render(runner, RUNNERS | TAG_PUSH | matrix), expected)

    def test_macos_builds_attach_their_cache_volume(self):
        for name, workflow, block, _, _, scope in self.macos_builds():
            with self.subTest(workflow=name):
                self.assertIn("      - 'scripts/ci-macos-volume.sh'\n      - 'scripts/ci-volume-budget.sh'\n", workflow)
                steps = block.split("\n      - ")
                index, = [i for i, step in enumerate(steps) if "scripts/ci-macos-volume.sh " in step]
                self.assertIn(f"run: scripts/ci-macos-volume.sh {scope}", steps[index])
                self.assertIn("if: runner.os == 'macOS' && runner.environment == 'self-hosted' && "
                              "startsWith(vars.SPARKLES_RUNNER_MACOS, 'namespace-profile-')\n", steps[index])
                # The script comes from the checkout, and each later tool reads its settings.
                self.assertTrue(any("checkout" in step for step in steps[:index]))
                for step in steps[1:index]:
                    self.assertNotRegex(step, r"setup-rust|boxington|binding-tools|setup-gradle|pnpm|setup-node")
                gc, = [step for step in steps if "name: Collect the Namespace mbx cache" in step]
                self.assertIn("env.SPARKLES_NVME != '' && steps.boxington.outcome == 'success'", gc)
                self.assertIn(VOLUME_GC, gc)
                self.assertRegex(block, r"(?:id: boxington|\*builder-boxington)")
                # GitHub's caches serve only the hosted runner.
                for step in steps:
                    if re.search(r"uses: (Swatinem/rust-cache|actions/cache/(restore|save))@", step):
                        self.assertIn("runner.environment == 'github-hosted'", step)
        node = job((WORKFLOWS / "node-packages.yml").read_text(), "native")
        self.assertIn("steps.namespace.outputs.volume != 'true' && env.SPARKLES_NVME == '' && 'pnpm'", node)
        self.assertIn("cache-disabled: ${{ steps.namespace.outputs.volume == 'true' || env.SPARKLES_NVME != '' }}",
                      job((WORKFLOWS / "jvm-bindings.yml").read_text(), "natives"))

    def test_macos_job_count_follows_the_runner(self):
        server = (WORKFLOWS / "server-artifacts.yml").read_text()
        desktop = (WORKFLOWS / "desktop.yml").read_text()
        native = setting(server, job(server, "desktop"), "CARGO_BUILD_JOBS")
        bundle = setting(desktop, job(desktop, "bundle-macos"), "CARGO_BUILD_JOBS")
        apple, windows = ({"matrix.target": target} for target in ("aarch64-apple-darwin", "x86_64-pc-windows-msvc"))
        for label, context, namespace in self.scenarios():
            with self.subTest(event=label):
                expected = "4" if namespace else "2"
                self.assertEqual(render(native, context | apple), expected)
                self.assertEqual(render(bundle, context), expected)
                self.assertEqual(render(native, context | windows), "1")
        # Only the Namespace profile is known to have the memory for four jobs.
        other = TAG_PUSH | {"vars.SPARKLES_RUNNER_MACOS": "macos-other"}
        self.assertEqual((render(native, other | apple), render(bundle, other)), ("2", "2"))

    def test_windows_bundle_uses_every_hosted_cpu(self):
        desktop = (WORKFLOWS / "desktop.yml").read_text()
        jobs = setting(desktop, job(desktop, "bundle"), "CARGO_BUILD_JOBS")
        for label, context, namespace in self.scenarios():
            with self.subTest(event=label):
                self.assertEqual(render(jobs, context | {"matrix.os": "windows-latest"}), "4")
                self.assertEqual(render(jobs, context | {"matrix.os": "ubuntu-24.04"}), "default" if namespace else "2")
        # The bindings build the same crates on the same image without a limit.
        for name in ("python-wheels", "node-packages", "jvm-bindings", "windows-storage"):
            self.assertNotIn("CARGO_BUILD_JOBS", (WORKFLOWS / f"{name}.yml").read_text(), name)

    def test_hosted_windows_bundle_keeps_its_objects_in_githubs_cache(self):
        desktop = (WORKFLOWS / "desktop.yml").read_text()
        step, = [step for step in job(desktop, "bundle").split("\n      - ") if "jdx/mr-boxington-action@" in step]
        backend = setting(desktop, step, "backend")
        for system, environment, expected in (("Windows", "github-hosted", "github"), ("Windows", "self-hosted", "local"),
                                              ("Linux", "self-hosted", "local"), ("Linux", "github-hosted", "local")):
            with self.subTest(system=system, environment=environment):
                self.assertEqual(render(backend, {"runner.os": system, "runner.environment": environment}), expected)
        # The target payload turns on incremental compilation, which released binaries must not use.
        self.assertEqual(setting(desktop, step, "github-cache-mode"), "objects")
        # Tags read only what main saved. This workflow has no main push, so a dispatch there saves.
        triggers = desktop.split("\non:\n", 1)[1].split("\njobs:\n", 1)[0]
        self.assertNotRegex(triggers, r"(?m)^  push:")
        save = setting(desktop, step, "save-on-workflow-dispatch")
        for ref, saves in (("refs/heads/main", True), ("refs/heads/topic", False), ("refs/tags/" + TAG, False)):
            self.assertEqual(render(save, {"github.ref": ref}), str(saves), ref)
        # A tag restores the newest entry of its key's family, and the pruning script needs the SHA suffix.
        key, prefix = setting(desktop, step, "cache-key"), setting(desktop, step, "restore-keys")
        self.assertEqual(key, prefix + "${{ github.sha }}")
        self.assertIn(f"-mbx{setting(desktop, step, 'version')}-", prefix)
        self.assertRegex(prefix, r"^mbx-store-desktop-.*runner\.os.*runner\.arch.*hashFiles\('rust-toolchain\.toml'\)")
        # A collection limit here would evict restored objects during the build.
        self.assertNotIn("MBX_GC_", desktop)

    def test_macos_builds_keep_the_deployment_target(self):
        for name, _, block, _, _, _ in self.macos_builds():
            with self.subTest(workflow=name):
                settings = block.split("\n    env:\n", 1)[1].split("\n    steps:", 1)[0]
                self.assertRegex(settings, r"(?m)^      MACOSX_DEPLOYMENT_TARGET: ['\"]11\.0['\"]$")
                self.assertEqual(block.count("MACOSX_DEPLOYMENT_TARGET:"), 1)
        # Tauri's build command replaces the variable with this setting, which defaults to 10.13.
        tauri = json.loads((ROOT / "desktop/src-tauri/tauri.conf.json").read_text())
        self.assertEqual(tauri["bundle"]["macOS"]["minimumSystemVersion"], "11.0")

    def test_server_jobs_expect_the_macos_runner_that_they_select(self):
        workflow = (WORKFLOWS / "server-artifacts.yml").read_text()
        for name in ("desktop", "collect"):
            expected = setting(workflow, job(workflow, name), "SPARKLES_MACOS_BUILDER")
            for label, context, namespace in self.scenarios():
                with self.subTest(job=name, event=label):
                    self.assertEqual(render(expected, context), MACOS if namespace else MACOS_HOSTED)

    def test_release_builds_attach_their_cache_volume(self):
        scopes = (ROOT / "scripts/ci-rust-volume.sh").read_text().split('case "$scope" in', 1)[1].split("esac", 1)[0]
        for name, build, _, runner, _, scope in BUILDS:
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            block = job(workflow, build)
            if "    steps: *linux-steps\n" in block:
                block = job(workflow, "linux")
            with self.subTest(workflow=name, job=build, runner=runner):
                if scope is None:
                    self.assertNotIn("setup-rust-toolchain@", block)
                    continue
                step, = [step for step in block.split("\n      - ") if "scripts/ci-rust-volume.sh " in step]
                self.assertIn(f"run: scripts/ci-rust-volume.sh {scope}", step)
                guard = re.search(r"^        if: (.*)$", step, re.M)[1]
                variable, = [key for key, value in RUNNERS.items() if value == runner]
                self.assertIn(f"startsWith({variable}, 'namespace-profile-')", guard)
                for name_ in re.findall(r"[\w-]+", scope.replace("${{ matrix.libc }}", "manylinux")):
                    self.assertRegex(scopes, rf"[ |]{name_}[ |)]")

    def test_volume_stores_keep_their_objects(self):
        # Every build that compiles on the runner collects its store to the volume's free part.
        # The container builders collect their own stores.
        for name, build, matrix, _, _, scope in BUILDS:
            if scope in (None, "server-musl", "node-musl"):
                continue
            with self.subTest(workflow=name, job=build, **matrix):
                block = job((WORKFLOWS / f"{name}.yml").read_text(), build)
                steps = block.split("\n      - ")
                gc, = [step for step in steps if "name: Collect the Namespace mbx cache" in step]
                self.assertIn("if: ${{ !cancelled() && env.SPARKLES_NVME != '' && "
                              "steps.boxington.outcome == 'success' }}\n", gc)
                self.assertIn(VOLUME_GC, gc)
                # A limit on the step would replace the script's.
                self.assertNotIn("MBX_GC_MAX", gc)
                self.assertRegex(block, r"(?:id: boxington|\*builder-boxington)")
        for name in ("server-artifacts", *NAMES):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            self.assertEqual(text.count("name: Collect the Namespace mbx cache"), text.count(VOLUME_GC), name)
            self.assertNotRegex(text, r"MBX_GC_MAX_(?:TOTAL_)?SIZE[:=] ?(?:[46]|35|40)GiB", name)
        # Collection during a build reads the same limits, which replace the workflow's own.
        for script in ("ci-rust-volume.sh", "ci-macos-volume.sh"):
            text = (ROOT / "scripts" / script).read_text()
            self.assertIn('ci-volume-budget.sh" limits "$root")\n', text, script)
            self.assertIn('  echo "$limits"\n', text, script)
        for path in ("scripts/ci-linux-artifact.sh", ".github/actions/linux-release/action.yml"):
            self.assertIn('(-e MBX_GC_MAX_SIZE="${MBX_GC_MAX_SIZE:?}" '
                          '-e MBX_GC_MAX_TOTAL_SIZE="${MBX_GC_MAX_TOTAL_SIZE:?}")', (ROOT / path).read_text(), path)

    def test_hosted_binding_stores_fit_githubs_cache(self):
        for name, build in (("python-wheels", "linux"), ("node-packages", "native"), ("jvm-bindings", "natives")):
            with self.subTest(workflow=name):
                workflow = (WORKFLOWS / f"{name}.yml").read_text()
                self.assertIn("\n  MBX_GC_MAX_SIZE: 2GiB\n", workflow.split("\njobs:\n", 1)[0])
                steps = job(workflow, build).split("\n      - ")
                for action in ("restore", "save"):
                    step, = [step for step in steps if f"uses: actions/cache/{action}@" in step]
                    self.assertIn("runner.environment == 'github-hosted'", step)
                    self.assertRegex(step, r"path: [&*]mbx-store")
                collect, = [step for step in steps if "name: Collect the mbx store to its size limit" in step]
                self.assertIn("if: ${{ env.SPARKLES_NVME == '' && ", collect)
                self.assertNotIn("MBX_GC_MAX", collect)

    def test_wheel_container_uses_the_mounted_volume(self):
        workflow = (WORKFLOWS / "python-wheels.yml").read_text()
        block = job(workflow, "linux")
        steps = block.split("\n      - ")
        build, = [step for step in steps if "name: Build the wheel\n" in step]
        options = build.split("docker-options: >-\n", 1)[1].split("          # Maturin first", 1)[0]
        script = build.split("before-script-linux: |\n", 1)[1].split("          args:", 1)[0]

        def evaluate(text, env):
            """Substitute the env and format expressions, and blank the github ones."""
            def value(match):
                code = re.sub(r"\benv\.(\w+)", lambda name: repr(env.get(name[1], "")), match[1])
                code = re.sub(r"\b(?:github|matrix)\.\w+", "'x'", code).replace("&&", "and").replace("||", "or")
                return str(eval(code.strip(), {"__builtins__": {}, "format": str.format}))
            return re.sub(r"\$\{\{(.*?)\}\}", value, text)

        root = "/cache/sparkles-v2-python-manylinux"
        volume = {"SPARKLES_NVME": root, "MBX_CACHE_DIR": f"{root}/wheel/mbx", "CARGO_HOME": f"{root}/wheel/cargo",
                  "MBX_GC_MAX_SIZE": "21GiB", "MBX_GC_MAX_TOTAL_SIZE": "24GiB"}
        hosted = {"MBX_CACHE_DIR": "/work/.cache/mbx", "CARGO_HOME": "/work/.cache/cargo"}
        on_volume = evaluate(options, volume).split()
        for pair in (["--volume", "/cache:/cache"], ["-e", f"RUSTUP_HOME={root}/wheel/container-rustup"],
                     ["-e", "MBX_GC_MAX_SIZE=21GiB"], ["-e", "MBX_GC_MAX_TOTAL_SIZE=24GiB"],
                     ["-e", f"MBX_CACHE_DIR={root}/wheel/mbx"]):
            self.assertIn(pair, [on_volume[i:i + 2] for i in range(len(on_volume))])
        on_hosted = evaluate(options, hosted).split()
        self.assertIn("MBX_CACHE_DIR=/work/.cache/mbx", on_hosted)
        for absent in ("/cache:/cache", "RUSTUP_HOME", "MBX_GC_MAX"):
            self.assertNotIn(absent, " ".join(on_hosted))
        # The target is another mount, where hard links to the store would fail.
        for rendered in (on_volume, on_hosted):
            self.assertIn("MBX_CACHE_LINKS=0", rendered)
        for env in (volume, hosted):
            self.assertIn(f"export CARGO_HOME='{env['CARGO_HOME']}'\n", evaluate(script, env))
        # The defaults hold until the volume script replaces them.
        self.assertIn("      CARGO_HOME: ${{ github.workspace }}/.cache/cargo\n"
                      "      MBX_CACHE_DIR: ${{ github.workspace }}/.cache/mbx\n", block)
        # The host collects the store only after it owns the container's files.
        names = [step.split("\n", 1)[0] for step in steps]
        owner, collect = (names.index(f"name: {name}") for name in
                          ("Restore host ownership of container cache files", "Collect the Namespace mbx cache"))
        self.assertLess(names.index("name: Build the wheel"), owner)
        self.assertLess(owner, collect)
        restore = textwrap.dedent(steps[owner].split("run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            (base / "sudo").write_text('#!/bin/sh\necho "$@" >> calls\n')
            (base / "sudo").chmod(0o755)
            (base / ".cache").mkdir()
            (base / "nvme/wheel").mkdir(parents=True)
            for nvme, expected in (("", [".cache"]), (f"{base}/nvme", [".cache", f"{base}/nvme/wheel"])):
                (base / "calls").write_text("")
                env = dict(os.environ, PATH=f"{base}:{os.environ['PATH']}", SPARKLES_NVME=nvme)
                subprocess.run(["bash", "-euc", restore], cwd=base, env=env, check=True)
                self.assertEqual([line.split()[-1] for line in (base / "calls").read_text().splitlines()], expected)

    def test_windows_server_store_holds_a_release_build(self):
        workflow = (WORKFLOWS / "server-artifacts.yml").read_text()
        self.assertEqual(re.findall(r"'MBX_GC_MAX_SIZE=(\w+)' >> \$env:GITHUB_ENV", workflow), ["2GiB"])
        self.assertIn("- &windows-build\n", job(workflow, "desktop"))
        self.assertIn("- *windows-build\n", job(workflow, "windows-validation"))

    def test_server_container_and_jobs_follow_the_runner(self):
        workflow = (WORKFLOWS / "server-artifacts.yml").read_text()
        build = job(workflow, "build")
        remote = setting(workflow, job(workflow, "images"), "if")
        local = setting(workflow, job(workflow, "images-local"), "if")
        for label, context, namespace in self.scenarios():
            with self.subTest(event=label):
                options = render(setting(workflow, build, "options"), context)
                self.assertEqual("--memory 30g --memory-swap 34g" in options, namespace)
                self.assertEqual("--cpus 4 --memory 14g" in options, not namespace)
                self.assertEqual("--volume /cache:/cache --volume /gitmirror:/gitmirror" in options, namespace)
                self.assertEqual(render(setting(workflow, build, "CARGO_BUILD_JOBS"), context),
                                 "default" if namespace else "1")
                self.assertEqual(render(remote, context) == "True", namespace)
                self.assertEqual(render(local, context) == "True", not namespace)
        # A larger runner from another provider has neither the volume nor the remote builders.
        other = TAG_PUSH | {"vars.SPARKLES_RUNNER_LARGE": "ubuntu-large"}
        options = render(setting(workflow, build, "options"), other)
        self.assertIn("--memory 30g", options)
        self.assertNotIn("/cache", options)
        self.assertEqual((render(remote, other), render(local, other)), ("False", "True"))

    def test_privileged_jobs_stay_on_github_runners(self):
        hosted = {
            "release": ("preflight", "images", "chart", "release-ready", "pypi", "npm", "maven", "draft", "promote",
                        "homebrew-tap"),
            "server-artifacts": ("production-ui", "collect", "images", "images-arm", "images-local", "images-local-arm"),
            "python-wheels": ("collect", "attest", "prune-caches"),
            "node-packages": ("collect", "attest", "prune-caches"),
            "jvm-bindings": ("publish", "attest", "prune-caches"),
            "desktop": ("publish-macos", "publish-cask", "publish-desktop-assets", "publish-updater"),
        }
        checked = {name: set() for name in hosted}
        for path in sorted(WORKFLOWS.glob("*.yml")):
            workflow = path.read_text()
            for name in re.findall(r"(?m)^  ([\w-]+):\n", workflow.split("\njobs:\n", 1)[1]):
                block = job(workflow, name)
                named = name in hosted.get(path.stem, ())
                privileged = re.search(r": write\b|permissions: [&*]|secrets\.|attest-build-provenance", block)
                if not (named or privileged or path.stem == "advisories") or "    runs-on: " not in block:
                    continue
                checked.setdefault(path.stem, set()).add(name)
                with self.subTest(workflow=path.stem, job=name):
                    runner = setting(workflow, block, "runs-on")
                    if runner == "${{ matrix.runner }}":
                        shared = re.search(r"strategy: \*([\w-]+)", block)
                        matrix = workflow.split(f"strategy: &{shared[1]}\n", 1)[1] if shared else block
                        runners = re.findall(r"runner: (.*?)[,}\n]", matrix.split("    runs-on:", 1)[0])
                        self.assertTrue(runners)
                        self.assertLessEqual(set(runners), {X64_HOSTED, ARM_HOSTED})
                    elif named:
                        self.assertEqual(runner, X64_HOSTED)
                    else:
                        self.assertNotIn("vars.", runner)
                        self.assertNotIn("self-hosted", runner)
        for name, jobs in hosted.items():
            self.assertLessEqual(set(jobs), checked[name], name)


if __name__ == "__main__":
    unittest.main()

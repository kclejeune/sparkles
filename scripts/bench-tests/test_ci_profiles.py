"""Exercise local CI profile selection without building workspace crates."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import os
import re
from pathlib import Path
import subprocess
import tempfile
import textwrap
import tomllib
import unittest

# scripts/ci.sh --changed narrows the lint and test tasks through this variable. The
# task commands below run as a full run would, whatever the caller narrowed. Gate JUnit
# retention runs are covered by test_ci_junit.py and must not leak from an enclosing gate
# into these mock task shells.
os.environ.pop("SPARKLES_CHANGED_PACKAGES", None)
os.environ.pop("SPARKLES_CI_GATE_RUN", None)
os.environ.pop("SPARKLES_CI_GATE_RUNS", None)

ROOT = Path(__file__).resolve().parents[2]

FULL_TASKS = {
    "fmt:check", "ui:fmt:check", "node:fmt:check", "lint:shell", "lint:doc-paths",
    "test:bench-scripts", "api:check", "client:types:check", "lint", "ui:check",
    "fmt:wasm", "py:lint", "jvm:lint", "node:lint", "test", "ui:test", "py:test",
    "jvm:rust-test", "jvm:test", "node:test:common", "node:test:client", "node:test:engine", "node:client:check", "licenses:check",
    "test:quickstart",
}
FAST_TASKS = {
    "fmt:check", "lint:shell", "lint:doc-paths", "api:check", "client:types:check",
    "lint", "test",
}
FEATURE_TASKS = {"lint:features", "test:features"}


class CiProfiles(unittest.TestCase):
    def run_profile(self, *args, failing="", notify_completed=False, stop_before_failure=False):
        with tempfile.TemporaryDirectory(prefix="sparkles-ci-profile-") as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "bin").mkdir()
            script = root / "scripts/ci.sh"
            (root / "scripts/ci-retain-junit.py").write_bytes((ROOT / "scripts/ci-retain-junit.py").read_bytes())
            source = (ROOT / "scripts/ci.sh").read_text()
            if notify_completed:
                # Notify Bash of each completion with the lease holder still running.
                # A DEBUG trap or an external sleep can clear the notified jobs
                # before wait -n sees them, hiding the hang on Bash 5.2.
                hook = "  wait_recorded() {\n"
                self.assertIn(hook, source)
                source = source.replace(
                    hook,
                    hook + '    for ci_pid in "${!pids[@]}"; do\n'
                    '      while kill -0 "$ci_pid" 2>/dev/null; do :; done\n'
                    '    done\n'
                    '    jobs > /dev/null\n',
                )
            script.write_text(source)
            frontend = root / "bin/mise"
            frontend.write_text(
                '#!/bin/bash\n'
                'printf "%s\\n" "$*" >> "$CI_CALLS"\n'
                'if [[ -n "$CI_FAIL_TASK" && " ${*: -1} " == " $CI_FAIL_TASK " ]]; then\n'
                '  if [[ "$CI_STOP_BEFORE_FAILURE" == 1 ]]; then\n'
                '    kill -STOP "$PPID" || exit 30\n'
                '    sleep 0.2\n'
                '    kill -CONT "$PPID" || exit 31\n'
                '  fi\n'
                '  exit 29\n'
                'fi\n'
            )
            frontend.chmod(0o755)
            # The lease holder, as mbx runs it: the command after `sparkles-task --`.
            leaser = root / "bin/mbx"
            leaser.write_text('#!/bin/sh\n[ "$1" = sparkles-task ] || exit 23\nshift 2\nexec "$@"\n')
            leaser.chmod(0o755)
            calls = root / "calls"
            env = dict(os.environ, PATH=str(root / "bin") + os.pathsep + os.environ["PATH"],
                       CI_CALLS=str(calls), CI_FAIL_TASK=failing,
                       CI_STOP_BEFORE_FAILURE=str(int(stop_before_failure)))
            env.pop("SPARKLES_CI_LEASED", None)
            result = subprocess.run(["bash", str(script), "--jobs", "2", *args],
                                    cwd=root, env=env, capture_output=True, text=True, timeout=20)
            lines = calls.read_text().splitlines()
            receipts = {"fmt:rust:check": "fmt:check", "clippy": "lint", "licenses:ui:check": "licenses:check"}
            tasks = [receipts.get(line.split()[-1], line.split()[-1]) for line in lines
                     if line.startswith("run --output interleave")]
            return result, tasks, lines

    def test_default_preserves_full_suite_without_exhaustive_feature_builds(self):
        result, tasks, _ = self.run_profile()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(tasks), FULL_TASKS)
        self.assertEqual(len(tasks), len(FULL_TASKS))

    def test_exhaustive_features_adds_both_checks_once(self):
        result, tasks, lines = self.run_profile("--exhaustive-features", "--force")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(tasks), FULL_TASKS | FEATURE_TASKS)
        self.assertEqual(len(tasks), len(FULL_TASKS | FEATURE_TASKS))
        self.assertEqual(tasks.count("lint:features"), 1)
        self.assertEqual(tasks.count("test:features"), 1)
        self.assertTrue(all("--force" in line for line in lines if "--skip-deps" in line))
        self.assertIn("py:test", tasks)

    def test_named_and_fast_profiles_can_opt_in_without_duplicates(self):
        for selection in (("lint:features",), ("--fast",)):
            with self.subTest(selection=selection):
                result, tasks, _ = self.run_profile(*selection, "--exhaustive-features")
                self.assertEqual(result.returncode, 0, result.stderr)
                expected = FEATURE_TASKS if selection == ("lint:features",) else FAST_TASKS | FEATURE_TASKS
                self.assertEqual(set(tasks), expected)
                self.assertEqual(len(tasks), len(expected))
                self.assertEqual(tasks.count("lint:features"), 1)
                self.assertEqual(tasks.count("test:features"), 1)
                self.assertNotIn("py:test", tasks)

    def test_check_graphs_run_their_leaves_without_expanding_fast(self):
        result, _, lines = self.run_profile("--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        for task in ("api:check", "lint:shell", "lint:doc-paths"):
            line, = [line for line in lines if line.endswith(" " + task)]
            self.assertNotIn("--skip-deps", line)
        for task in ("fmt:rust:check", "clippy"):
            self.assertTrue(any(line.endswith("--skip-deps " + task) for line in lines))

    def test_default_fast_preserves_its_exact_suite(self):
        result, tasks, _ = self.run_profile("--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(tasks), FAST_TASKS)
        self.assertEqual(len(tasks), len(FAST_TASKS))

    def test_api_and_client_check_failures_propagate(self):
        for failing in ("api:check", "client:types:check"):
            with self.subTest(failing=failing):
                result, tasks, _ = self.run_profile("--fast", failing=failing)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(set(tasks), FAST_TASKS)
                self.assertEqual(len(tasks), len(FAST_TASKS))
                self.assertIn("exit 29", result.stdout)

    def test_failed_native_staging_blocks_engine_tests(self):
        result, tasks, lines = self.run_profile("node:test:engine", failing="node:native")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(tasks, [])
        self.assertIn("node:build:engine ::: node:native", lines[0])

    def test_explicit_feature_task_still_runs_and_failure_propagates(self):
        result, tasks, _ = self.run_profile("test:features", failing="test:features")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(tasks, ["test:features"])
        self.assertIn("exit 29", result.stdout)

    def test_completed_job_notifications_preserve_success_and_failure(self):
        # Cover the final drain and the reap that makes room in a full queue.
        for selection in (("lint:doc-paths",), ("lint:doc-paths", "lint:shell", "fmt:check")):
            for failing, expected in (("", 0), ("lint:doc-paths", 1)):
                with self.subTest(selection=selection, failing=failing):
                    result, tasks, _ = self.run_profile(
                        *selection, failing=failing, notify_completed=True,
                    )
                    self.assertEqual(result.returncode, expected, result.stderr)
                    self.assertEqual(set(tasks), set(selection))
                    self.assertNotIn("unbound variable", result.stderr)
                    if failing:
                        self.assertIn("exit 29", result.stdout)

    def test_final_drain_waits_for_resumed_task_failure(self):
        # The mock mise stops its parent, the run_task subshell tracked by CI.
        result, tasks, _ = self.run_profile(
            "lint:doc-paths", failing="lint:doc-paths", stop_before_failure=True,
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(tasks, ["lint:doc-paths"])
        self.assertIn("exit 29", result.stdout)
        self.assertIn("CI failed: lint:doc-paths", result.stdout)

    def test_mise_flag_reaches_local_gate(self):
        task = tomllib.loads((ROOT / "mise.toml").read_text())["tasks"]["ci"]
        self.assertIn('flag "--exhaustive-features"', task["usage"])
        self.assertIn("${usage_exhaustive_features:+--exhaustive-features}", task["run"])


class HostedTooling(unittest.TestCase):
    def setUp(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.checks = workflow.split("\n  checks:\n")[1].split("\n  clippy:\n")[0]
        self.assertIn("tooling_base: ${{ github.event.pull_request.base.sha || "
                      "steps.rust-base.outputs.rust_base }}", workflow)
        step = self.checks.split("id: tooling\n")[1].split("\n      - ", 1)[0]
        self.assertIn("BASE: ${{ needs.changes.outputs.tooling_base }}", step)
        self.command = textwrap.dedent(step.split("run: |\n")[1])
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        self.git("init", "-q")
        self.base = self.commit("README.md")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, text=True).strip()

    def commit(self, name):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(name)
        self.git("add", name)
        self.git("commit", "-qm", name)
        return self.git("rev-parse", "HEAD")

    def skipped(self, event="push", ref="refs/heads/main"):
        output = self.repo / "output"
        output.write_text("")
        env = dict(os.environ, BASE=self.base, GITHUB_OUTPUT=str(output),
                   GITHUB_EVENT_NAME=event, GITHUB_REF=ref)
        subprocess.run(["bash", "-eo", "pipefail", "-c", self.command], cwd=self.repo,
                       env=env, check=True, capture_output=True, timeout=10)
        return output.read_text().strip() == "skip=true"

    def test_only_ordinary_diffs_can_skip_the_slow_suites(self):
        self.commit("crates/sparkles-core/src/lib.rs")
        self.assertTrue(self.skipped())
        self.assertTrue(self.skipped("pull_request", "refs/pull/2/merge"))
        self.assertFalse(self.skipped("push", "refs/tags/v1.0.0"))
        for event in ("schedule", "workflow_dispatch", "release", "merge_group"):
            self.assertFalse(self.skipped(event), event)
        for base in ("", "invalid", "0" * 40):
            self.base = base
            self.assertFalse(self.skipped(), base)

    def test_tooling_changes_include_coalesced_pushes_and_renames_out(self):
        for path in ("scripts/release.sh", ".github/workflows/ci.yml", "mise.toml", "Dockerfile",
                     "compose.yaml", "deploy/helm/chart.yaml", "nix/package.nix", "Cargo.lock",
                     "crates/example/Cargo.toml", "ui/package.json", "desktop/src-tauri/tauri.conf.json",
                     "js/engine/index.ts", "website/pnpm-lock.yaml", "crates/sparkles-py/pyproject.toml"):
            with self.subTest(path=path):
                tip = self.commit(path)
                self.assertFalse(self.skipped())
                self.base = tip
        self.commit("scripts/tool.py")
        self.commit("ui/src/app.css")
        self.assertFalse(self.skipped())
        self.base = self.git("rev-parse", "HEAD")
        self.git("mv", "scripts/tool.py", "old.py")
        self.git("commit", "-qm", "move out of scripts")
        self.assertFalse(self.skipped())

    def test_only_slow_steps_use_the_skip_condition(self):
        guarded = [step.splitlines()[0] for step in self.checks.split("      - name: ")
                   if "if: ${{ !cancelled() && steps.tooling.outputs.skip != 'true' }}" in step]
        self.assertEqual(guarded, ["Helm, Kustomize and Compose packaging",
                                   "Benchmark scripts and crash harness (mise run test:bench-scripts)"])
        self.assertIn("if: ${{ !cancelled() && steps.tooling.outputs.skip == 'true' }}", self.checks)


class BrowserE2E(unittest.TestCase):
    """The workflow that runs ui/tests/e2e against a real server."""

    def setUp(self):
        spec = importlib.util.spec_from_file_location("select_checks", ROOT / "scripts/gate/select-checks.py")
        self.gs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.gs)
        self.workflow = (ROOT / ".github/workflows/browser-e2e.yml").read_text()
        self.triggers = self.workflow.split("\non:\n")[1].split("\npermissions:\n")[0]
        self.e2e = self.workflow.split("\n  e2e:\n")[1].split("\n  prune-caches:\n")[0]

    def patterns(self, event, key):
        block = re.search(rf"^  {event}:\n((?:    .*\n)+)", self.triggers, re.M)[1]
        listed = re.search(rf"^    {key}:\n((?:      .*\n?)+)", block, re.M)[1]
        found = re.findall(r"^      - '([^']+)'$", listed, re.M)
        self.assertEqual(len(found), len([x for x in listed.splitlines() if x.strip()[0] != "#"]))
        return found

    def test_pull_requests_run_it_for_the_ui_and_the_http_surface_only(self):
        paths = self.patterns("pull_request", "paths")
        for path in ("ui/src/routes/+layout.svelte", "ui/src/lib/api.ts", "ui/tests/e2e/forms.spec.ts",
                     "ui/tests/helpers/query.ts", "ui/playwright.config.ts", "ui/pnpm-lock.yaml",
                     "crates/sparkles-http/src/graph.rs", "crates/sparkles-server/src/ui.rs",
                     "crates/sparkles-runtime/src/auth/api.rs", "crates/sparkles-fmt-wasm/src/lib.rs",
                     "scripts/build-fmt-wasm.sh", "Cargo.lock", ".github/workflows/browser-e2e.yml",
                     "mise.toml", ".cargo/config.toml", "vendor/spargebra/src/lib.rs", "vendor/oxrdfxml/Cargo.toml"):
            self.assertTrue(self.gs.workflow_selects(path, paths), path)
        for path in ("README.md", "ui/README.md", "ui/src/lib/api.test.ts", "ui/mock/server.mjs",
                     "ui/tests/mock/models.spec.ts", "ui/tests/perf/map.spec.ts", "docs/FEATURES.md",
                     "crates/sparkles-core/src/lib.rs", "crates/sparkles-http/tests/it/main.rs",
                     "crates/sparkles-py/src/lib.rs", "js/client/src/index.ts", "scripts/bench.sh",
                     ".github/workflows/ci.yml", "website/mise.toml"):
            self.assertFalse(self.gs.workflow_selects(path, paths), path)

    def test_main_runs_it_for_engine_changes_and_every_release_tag(self):
        push = re.search(r"^  push:\n((?:    .*\n)+)", self.triggers, re.M)[1]
        self.assertIn("    branches: [main]\n", push)
        self.assertIn("    tags: ['v*']\n", push)
        ignored = self.patterns("push", "paths-ignore")
        for path in ("crates/sparkles-core/src/lib.rs", "ui/src/app.css", "Cargo.lock", "vendor/spargebra/src/lib.rs",
                     "mise.toml", ".cargo/config.toml"):
            self.assertFalse(self.gs.workflow_selects(path, ignored), path)
        for path in ("README.md", "docs/specs/X01.md", "ui/README.md", "website/astro.config.ts", "js/client/src/index.ts"):
            self.assertTrue(self.gs.workflow_selects(path, ignored), path)
        # A pull request never runs for a path that a push to main would ignore.
        self.assertFalse([p for p in self.patterns("pull_request", "paths")
                          if p[0] != "!" and self.gs.workflow_selects(p.replace("**", "x"), ignored)])
        self.assertIn("  workflow_dispatch:\n", self.triggers)

    def test_it_restores_the_dependency_cache_of_the_node_client_server(self):
        node = (ROOT / ".github/workflows/node-packages.yml").read_text()
        job = node.split("\n  client-server:\n")[1].split("\n  musl:\n")[0]
        # The collection step sets its limits after rust-cache and only on a Namespace volume.
        job = job.split("name: Collect the Namespace mbx cache\n")[0]

        def variables(text):
            return dict(re.findall(r"^ +((?:CARGO|MBX)_\w+): (.+)$", text, re.M))

        def setting(text, name):
            return re.search(rf"^ +{name}: (.+)$", text, re.M)[1]

        top = node.split("\nenv:\n")[1].split("\njobs:\n")[0]
        self.assertEqual(variables(self.e2e), variables(top) | variables(job))
        for name in ("shared-key", "env-vars"):
            self.assertEqual(setting(self.e2e, name), setting(job, name))
        for action in ("actions-rust-lang/setup-rust-toolchain@", "Swatinem/rust-cache@"):
            self.assertEqual(re.search(action + r"\w+", self.e2e)[0], re.search(action + r"\w+", job)[0])
        # Only the workflow that owns the cache saves it.
        self.assertIn("save-if: false", self.e2e)

    def test_the_server_digest_ignores_the_ui_and_follows_the_crates(self):
        step = self.e2e.split("id: inputs\n")[1].split("\n      # scripts/gha-cache-prune.py", 1)[0]
        command = textwrap.dedent(step.split("run: |\n")[1])
        with tempfile.TemporaryDirectory(prefix="sparkles-e2e-digest-") as directory:
            repo = Path(directory)
            (repo / "bin").mkdir()
            for tool in ("rustc", "ldd"):
                (repo / "bin" / tool).write_text(f"#!/bin/sh\necho {tool} 1\n")
                (repo / "bin" / tool).chmod(0o755)

            def digest(path):
                (repo / path).parent.mkdir(parents=True, exist_ok=True)
                (repo / path).write_text(path)
                subprocess.run(["git", "add", path], cwd=repo, check=True)
                subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid",
                                "-c", "commit.gpgsign=false", "commit", "-qm", path], cwd=repo, check=True)
                output = repo / "output"
                output.write_text("")
                subprocess.run(["bash", "-eo", "pipefail", "-c", command], cwd=repo, check=True, timeout=10,
                               env=dict(os.environ, GITHUB_OUTPUT=str(output), PATH=f"{repo}/bin:{os.environ['PATH']}"))
                return re.fullmatch(r"digest=([0-9a-f]{64})\n", output.read_text())[1]

            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            last = digest("crates/sparkles-http/src/lib.rs")
            for path in ("ui/src/app.css", "README.md", "docs/FEATURES.md", "js/a.ts", "scripts/bench.sh",
                         ".github/workflows/ci.yml"):
                self.assertEqual(digest(path), last, path)
            for path in ("crates/sparkles-core/src/lib.rs", "Cargo.lock", "vendor/a.rs", "testsuite/a.json",
                         "rust-toolchain.toml", "mise.toml", ".cargo/config.toml", "docs/openapi.json",
                         "scripts/build-fmt-wasm.sh",
                         ".github/workflows/browser-e2e.yml"):
                new = digest(path)
                self.assertNotEqual(new, last, path)
                last = new

    def cargo_actions_after_mise(self, job):
        """The actions of a job that run cargo after mise-action, or None for a job without both."""
        cargo = {"setup-rust-toolchain", "rust-cache"}
        steps = re.findall(r"uses: (?:jdx|actions-rust-lang|Swatinem)/([\w-]+)@", job)
        if "mise-action" not in steps or not cargo & set(steps):
            return None
        return [step for step in steps[steps.index("mise-action"):] if step in cargo]

    def test_cargo_steps_run_before_mise_wraps_cargo(self):
        # mise-action puts the cargo wrapper of mise.toml on the PATH. It runs mbx, which a
        # later step installs, so an earlier cargo call fails.
        self.assertIn('[wrappers.cargo]\ncommand = "mbx"\n', (ROOT / "mise.toml").read_text())
        checked = []
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            jobs = re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", path.read_text().split("\njobs:\n")[-1])
            for name, text in jobs:
                after = self.cargo_actions_after_mise(text)
                if after is None:
                    continue
                checked.append(f"{path.stem}/{name}")
                with self.subTest(workflow=path.stem, job=name):
                    self.assertEqual(after, [])
        self.assertIn("browser-e2e/e2e", checked)

    def test_the_cargo_order_check_covers_each_cargo_action_alone(self):
        mise = "      - uses: jdx/mise-action@v3\n"
        for action in ("actions-rust-lang/setup-rust-toolchain", "Swatinem/rust-cache"):
            with self.subTest(action=action):
                cargo = f"      - uses: {action}@v2\n"
                self.assertEqual(self.cargo_actions_after_mise(mise + cargo), [action.split("/")[1]])
                self.assertEqual(self.cargo_actions_after_mise(cargo + mise), [])
                self.assertIsNone(self.cargo_actions_after_mise(cargo))
        self.assertIsNone(self.cargo_actions_after_mise(mise))

    def test_it_saves_the_server_on_main_before_the_tests_and_prunes_it(self):
        save = self.e2e.index("actions/cache/save@")
        self.assertLess(save, self.e2e.index("pnpm --dir ui e2e"))
        self.assertIn("if: github.event_name == 'push' && github.ref == 'refs/heads/main' && "
                      "steps.server.outputs.cache-hit != 'true'", self.e2e[save:])
        spec = importlib.util.spec_from_file_location("gha_cache_prune", ROOT / "scripts/gha-cache-prune.py")
        prune = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(prune)
        prefix = re.search(r"scripts/gha-cache-prune\.py (\S+)\n", self.workflow)[1]
        key = re.search(r"^          key: (node-client-server\S+?)\$\{\{", self.e2e, re.M)[1] + "Linux-X64"
        self.assertTrue(key.startswith(prefix))
        self.assertEqual(prune.family(f"{key}-{'a' * 64}"), key)

    def test_a_failure_uploads_the_report_and_the_server_logs(self):
        upload = self.e2e.split("uses: actions/upload-artifact@")[1]
        self.assertIn("if: ${{ failure() }}", upload)
        for path in ("ui/playwright-report", "ui/test-results", ".artifacts/browser-e2e/logs"):
            self.assertIn(f"            {path}\n", upload)
        self.assertIn("include-hidden-files: true", upload)
        self.assertIn("SPARKLES_E2E_LOGS: ${{ github.workspace }}/.artifacts/browser-e2e/logs", self.e2e)
        self.assertIn("process.env.SPARKLES_E2E_LOGS", (ROOT / "ui/tests/e2e/global-setup.ts").read_text())
        self.assertNotIn("continue-on-error", self.workflow)

    def test_the_browser_tests_wait_for_conditions_and_not_for_a_time(self):
        for path in sorted((ROOT / "ui/tests/e2e").glob("*.ts")):
            self.assertNotIn("waitForTimeout", path.read_text(), path.name)


class ManualPlatformShells(unittest.TestCase):
    def commands(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text().split("  other-platforms:", 1)[1]
        runs = re.findall(r"        run: (?:\|\n((?:          [^\n]*\n?)+)|([^\n]+))", workflow)
        commands = ["\n".join(line[10:] for line in block.splitlines()) if block else scalar
                    for block, scalar in runs]
        return [command for command in commands if "mbx nextest" in command or "mbx test" in command]

    def test_macos_prepares_both_limits_and_linux_preserves_them(self):
        commands = self.commands()
        self.assertEqual(len(commands), 2)
        for platform in ("Linux", "macOS"):
            for command in commands:
                with self.subTest(platform=platform, command=command):
                    prefix = (
                        'before_soft=$(ulimit -S -c); before_hard=$(ulimit -H -c)\n'
                        'mbx() { if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then '
                        '[ "$(ulimit -S -c)" = "$before_soft" ] && [ "$(ulimit -H -c)" = "$before_hard" ]; '
                        'elif [ "$RUNNER_OS" = macOS ]; then '
                        '[ "$(ulimit -S -c)" = 0 ] && [ "$(ulimit -H -c)" = 0 ]; '
                        'else [ "$(ulimit -S -c)" = "$before_soft" ] && '
                        '[ "$(ulimit -H -c)" = "$before_hard" ]; fi; }\n'
                    )
                    result = subprocess.run(["bash", "-e", "-c", prefix + command],
                                            env=dict(os.environ, RUNNER_OS=platform),
                                            capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)

    def test_failed_macos_preparation_never_starts_tests(self):
        for command in self.commands():
            result = subprocess.run(
                ["bash", "-e", "-c", 'ulimit() { return 17; }; mbx() { '
                 'if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then return 0; fi; '
                 'echo unexpected-test; };\n' + command],
                env=dict(os.environ, RUNNER_OS="macOS"), capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 17, result.stderr)
            self.assertNotIn("unexpected-test", result.stdout)

    def test_manual_policy_probe_runs_before_preparation_and_suite(self):
        command = next(command for command in self.commands() if "mbx nextest" in command)
        prefix = (
            'ulimit() { echo preparation; builtin ulimit "$@"; }; '
            'mbx() { if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then '
            'echo policy; else echo suite; fi; };\n'
        )
        result = subprocess.run(["bash", "-e", "-c", prefix + command],
                                env=dict(os.environ, RUNNER_OS="macOS"),
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["policy", "preparation", "suite"])

    def test_failed_manual_policy_probe_blocks_suite(self):
        command = next(command for command in self.commands() if "mbx nextest" in command)
        prefix = (
            'mbx() { if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then '
            'return 19; fi; echo unexpected-suite; };\n'
        )
        result = subprocess.run(["bash", "-e", "-c", prefix + command],
                                env=dict(os.environ, RUNNER_OS="macOS"),
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 19, result.stderr)
        self.assertNotIn("unexpected-suite", result.stdout)


class LocalMacTestShells(unittest.TestCase):
    def commands(self):
        tasks = tomllib.loads((ROOT / "mise.toml").read_text())["tasks"]
        return tasks["test"]["run"][1:] + [tasks["test:cargo"]["run"]]

    def test_test_hosts_prepare_only_darwin_and_policy_runs_before_preparation(self):
        for platform in ("Linux", "Darwin"):
            for command in self.commands():
                with self.subTest(platform=platform, command=command):
                    prefix = (
                        'before_soft=$(ulimit -S -c); before_hard=$(ulimit -H -c)\n'
                        'uname() { printf "%s\\n" "$CI_TEST_PLATFORM"; }\n'
                        'mbx() { if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then '
                        'echo policy; [ "$(ulimit -S -c)" = "$before_soft" ] && '
                        '[ "$(ulimit -H -c)" = "$before_hard" ]; '
                        'elif [ "$CI_TEST_PLATFORM" = Darwin ]; then '
                        '[ "$(ulimit -S -c)" = 0 ] && [ "$(ulimit -H -c)" = 0 ]; '
                        'else [ "$(ulimit -S -c)" = "$before_soft" ] && '
                        '[ "$(ulimit -H -c)" = "$before_hard" ]; fi; }\n'
                    )
                    result = subprocess.run(["bash", "-c", prefix + command],
                                            env=dict(os.environ, CI_TEST_PLATFORM=platform),
                                            capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual("policy" in result.stdout,
                                     platform == "Darwin" and "--doc" not in command)

    def test_failed_preparation_or_policy_blocks_local_workspace_tests(self):
        for command in self.commands():
            for fail_policy in (False, True):
                if fail_policy and "--doc" in command:
                    continue
                with self.subTest(command=command, fail_policy=fail_policy):
                    prefix = (
                        'uname() { echo Darwin; }; '
                        'ulimit() { return 17; }; '
                        'mbx() { if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then '
                        f'return {19 if fail_policy else 0}; fi; '
                        'echo unexpected-workspace-tests; };\n'
                    )
                    result = subprocess.run(["bash", "-c", prefix + command],
                                            capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 19 if fail_policy else 17, result.stderr)
                    self.assertNotIn("unexpected-workspace-tests", result.stdout)


class StandaloneMacExample(unittest.TestCase):
    def test_example_preserves_each_failure_and_parent_shell_limits(self):
        blocks = re.findall(r"```sh\n(.*?)```", (ROOT / "docs/DEVELOPMENT.md").read_text(), re.S)
        example = next(block for block in blocks if "keys_require_explicit_process_preparation" in block)
        for failure, expected, stages in (
            ("", 0, ["policy", "prepare", "nextest", "doctest"]),
            ("policy", 19, ["policy"]),
            ("prepare", 17, ["policy", "prepare"]),
            ("nextest", 23, ["policy", "prepare", "nextest"]),
            ("doctest", 29, ["policy", "prepare", "nextest", "doctest"]),
        ):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory(prefix="sparkles-mac-example-") as directory:
                calls = Path(directory) / "calls"
                prefix = (
                    'before_soft=$(ulimit -S -c); before_hard=$(ulimit -H -c)\n'
                    'ulimit() { if [ "$*" = "-c 0" ]; then echo prepare >> "$CI_CALLS"; '
                    'if [ "$CI_FAIL_STAGE" = prepare ]; then return 17; fi; fi; builtin ulimit "$@"; }\n'
                    'mbx() { local stage status; '
                    'if [[ "$*" == *keys_require_explicit_process_preparation* ]]; then stage=policy; status=19; '
                    'elif [[ "$*" == *nextest* ]]; then stage=nextest; status=23; '
                    'else stage=doctest; status=29; fi; '
                    'echo "$stage" >> "$CI_CALLS"; '
                    'if [ "$CI_FAIL_STAGE" = "$stage" ]; then return "$status"; fi; }\n'
                )
                suffix = (
                    '\nresult=$?; '
                    '[ "$(builtin ulimit -S -c)" = "$before_soft" ] && '
                    '[ "$(builtin ulimit -H -c)" = "$before_hard" ] || exit 98; '
                    'exit "$result"\n'
                )
                result = subprocess.run(["bash", "-c", prefix + example + suffix],
                                        env=dict(os.environ, CI_CALLS=str(calls), CI_FAIL_STAGE=failure),
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, expected, result.stderr)
                self.assertEqual(calls.read_text().splitlines(), stages)


if __name__ == "__main__":
    unittest.main()

"""Check hosted CI selection against a dependency graph and real Git diffs."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]


def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ci = load("ci-select")
cc = load("changed-crates")
PACKAGES = {
    "sparkles-core": ("crates/sparkles-core", set()),
    "sparkles-owl": ("crates/sparkles-owl", {"sparkles-core"}),
    "sparkles": ("crates/sparkles", {"sparkles-owl"}),
    "sparkles-server": ("crates/sparkles-server", {"sparkles"}),
}


class Selection(unittest.TestCase):
    def select(self, *files):
        with patch.object(cc, "workspace", return_value=PACKAGES), patch.object(cc, "LIBS", {"sparkles"}):
            return ci.select(files, cc)

    def test_uses_reverse_dependencies_for_builds_and_doctests(self):
        self.assertEqual(self.select("crates/sparkles-core/src/lib.rs"), ci.ALL)
        self.assertEqual(self.select("crates/sparkles-owl/src/lib.rs"), {"owl", "rest", "clippy", "doctests"})
        self.assertEqual(self.select("crates/sparkles/src/lib.rs"), {"rest", "clippy", "doctests"})
        self.assertEqual(self.select("crates/sparkles-server/src/main.rs"), {"rest", "clippy"})
        self.assertEqual(self.select("crates/sparkles-ffi/src/lib.rs"), {"clippy"})

    def test_shared_or_unknown_inputs_override_every_narrow_decision(self):
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "mise.toml", "Dockerfile",
                     "scripts/ci-select.py", "scripts/new", "testsuite/new", "vendor/patch",
                     ".config/nextest.toml", ".github/workflows/node-packages.yml", ".github/actions/tool",
                     "docs/openapi.json", "docs/API.md", "crates/sparkles/Cargo.toml",
                     "crates/sparkles-ffi/Cargo.lock", "crates/sparkles-server/build.rs",
                     "crates/unknown/src/lib.rs", "unknown/path"):
            self.assertEqual(self.select("crates/sparkles-server/src/main.rs", path), ci.ALL, path)

    def test_only_known_non_rust_inputs_skip_the_rust_jobs(self):
        self.assertEqual(self.select("docs/USAGE.md", "docs/specs/test.md", "docs/images/a.png",
                                     "website/src/a.ts", "deploy/example", "nix/node.nix",
                                     "ui/src/abc.test.ts", "ui/src/index.svelte", "js/client/test/a.mjs",
                                     "jvm/sample-java/src/test/a.java"), set())
        for path in ("ui/src/lib/provider-presets.json", "ui/src/lib/pattern-fixtures.json",
                     "js/engine/src/lib.ts", "jvm/sparkles-jena/src/main/kotlin/Api.kt"):
            self.assertEqual(self.select(path), {"rest"}, path)
            self.assertEqual(self.select(path, "crates/sparkles-node/src/lib.rs"), {"rest", "clippy"})

    def test_no_base_and_failures_run_everything(self):
        for value in ("", "main", "a" * 39):
            self.assertEqual(ci.selection(value), ci.ALL)
        with patch.object(ci.subprocess, "run", side_effect=OSError):
            self.assertEqual(ci.selection("a" * 40), ci.ALL)
        with patch.object(ci.subprocess, "run"), patch.object(ci.subprocess, "check_output", return_value=b"x\0"), \
                patch.object(ci, "select", side_effect=RuntimeError("metadata unavailable")):
            self.assertEqual(ci.selection("a" * 40), ci.ALL)

    def test_real_diff_keeps_both_paths_and_handles_unusual_names(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)

            def git(*args):
                return subprocess.check_output(["git", *args], text=True, cwd=root).strip()

            def outputs(base, event="pull_request", ref="refs/pull/1/merge"):
                env = dict(os.environ, GITHUB_EVENT_NAME=event, GITHUB_REF=ref)
                result = subprocess.check_output([sys.executable, SCRIPTS / "ci-select.py", base],
                                                 text=True, cwd=root, env=env)
                return dict(line.split("=") for line in result.splitlines())

            git("init", "-q")
            (root / "docs").mkdir()
            (root / "Cargo.lock").write_text("initial")
            git("add", ".")
            git("commit", "-qm", "initial")
            base = git("rev-parse", "HEAD")
            (root / "Cargo.lock").rename(root / "docs/moved.md")
            git("add", "-A")
            git("commit", "-qm", "move")
            self.assertEqual(outputs(base), dict.fromkeys(ci.ALL, "true"))
            base = git("rev-parse", "HEAD")
            (root / "docs/line\nbreak.md").touch()
            git("add", ".")
            git("commit", "-qm", "docs")
            self.assertEqual(outputs(base), dict.fromkeys(ci.ALL, "false"))
            # A valid docs-only diff must never narrow any other event.
            for event, ref in (
                ("push", "refs/heads/main"),
                ("push", "refs/tags/v1.0.0"),
                ("merge_group", "refs/heads/gh-readonly-queue/main/pr-1"),
                ("workflow_dispatch", "refs/heads/main"),
                ("", ""),
            ):
                with self.subTest(event=event, ref=ref):
                    self.assertEqual(outputs(base, event, ref), dict.fromkeys(ci.ALL, "true"))


class RunnerSelection(unittest.TestCase):
    def test_only_trusted_large_builds_bypass_archives(self):
        workflow = (SCRIPTS.parent / ".github/workflows/ci.yml").read_text()
        self.assertIn("direct: ${{ !inputs.github-hosted && (github.event_name != 'pull_request' || "
                      "github.event.pull_request.head.repo.full_name == github.repository) && "
                      "vars.SPARKLES_RUNNER_LARGE && 'true' || 'false' }}", workflow)
        build = workflow.split("\n  build-rest:\n")[1].split("\n  build-core:\n")[0]
        self.assertIn("needs.changes.outputs.direct == 'true' && vars.SPARKLES_RUNNER_LARGE", build)
        self.assertIn("DIRECT: ${{ needs.changes.outputs.direct }}", build)
        self.assertIn('if [ "$DIRECT" = true ]; then exit 0; fi', build)
        uploads = build.split("uses: actions/upload-artifact@v4")[1:]
        archives = [step for step in uploads if "name: nextest-archive-" in step]
        self.assertEqual(len(archives), 5)
        for step in archives:
            self.assertIn("if: needs.changes.outputs.direct == 'false'", step)
        self.assertIn("server: ${{ steps.server.outputs.artifact-id }}", build)
        self.assertIn("id: server\n        if: ${{ !cancelled() && env.PART == 'rest' }}\n"
                      "        with:\n          name: server-debug", build)
        for job in ("pkcs11", "jena-clients"):
            client = workflow.split(f"\n  {job}:\n")[1].split("    steps:", 1)[0]
            self.assertIn("if: ${{ !cancelled() && needs.build-rest.outputs.server != '' }}", client)
        script = (SCRIPTS / "ci-test-archive.sh").read_text().split('elif [ "$part" = rest ]')[0]
        self.assertIn("run_tests rest -E 'not group(=timing)'", script)
        self.assertIn("run_tests timing -E 'group(=timing)' --test-threads=1", script)
        self.assertNotIn("mbx nextest archive", script)
        docs = workflow.split("\n  doctests:\n")[1].split("\n  test-rest:\n")[0]
        self.assertIn("needs.changes.outputs.direct == 'true' && vars.SPARKLES_RUNNER_LARGE", docs)
        self.assertIn("mbx test --locked --workspace --doc", docs)


class BindingWorkflows(unittest.TestCase):
    def test_main_pushes_coalesce_without_narrowing_the_build(self):
        for name in ("jvm-bindings", "node-packages", "python-wheels"):
            workflow = (SCRIPTS.parent / f".github/workflows/{name}.yml").read_text()
            self.assertIn("group: " + name + "-${{ github.ref }}-${{ (github.ref_type == 'tag' || "
                          "github.event_name == 'workflow_dispatch') && github.run_id || 'latest' }}",
                          workflow)
            self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", workflow)
            self.assertNotIn("github.event.before", workflow)
            self.assertNotIn("ci-select.py", workflow)
            self.assertIn("github.ref_type != 'tag' && github.event_name != 'workflow_dispatch'", workflow)

    def test_ci_boxington_versions_agree_with_container_and_cache_keys(self):
        import re
        root = SCRIPTS.parent
        version = re.search(r"local mbx_version=([\d.]+)", (SCRIPTS / "install-mbx-container.sh").read_text())[1]
        for path in [*root.glob(".github/workflows/*.yml"), root / ".github/actions/binding-tools/action.yml"]:
            text = path.read_text()
            for pin in re.findall(r"mr-boxington-action@[^\n]+\n\s+with:\n\s+backend: local\n\s+version: ([\d.]+)"
                                  r"|\bmbx([\d.]+)-|--version '=([\d.]+)'", text):
                self.assertEqual("".join(pin), version, path)

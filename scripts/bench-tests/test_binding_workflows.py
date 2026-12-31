"""Check native build reuse without building the bindings."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import textwrap
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
JVM = (WORKFLOWS / "jvm-bindings.yml").read_text()
NODE = (WORKFLOWS / "node-packages.yml").read_text()
PYTHON = (WORKFLOWS / "python-wheels.yml").read_text()


class ReleaseTag(unittest.TestCase):
    def test_remote_tag_lookup(self):
        workflow = (WORKFLOWS / "release-tag.yml").read_text()
        command = textwrap.dedent(workflow.split("run: |\n", 1)[1])
        head, other = "a" * 40, "b" * 40
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            git = root / "git"
            git.write_text("""#!/bin/bash
[[ $* == *'ls-remote --tags https://example.invalid/owner/repo.git refs/tags/v*' ]] || exit 1
echo "$REFS"
exit "$STATUS"
""")
            git.chmod(0o755)
            output = root / "output"
            env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", GITHUB_SHA=head,
                       GITHUB_SERVER_URL="https://example.invalid", GITHUB_REPOSITORY="owner/repo",
                       GITHUB_OUTPUT=str(output))
            for refs, status, tagged in [
                ("", 0, False),
                (f"{other}\trefs/tags/v1", 0, False),
                (f"{head}\trefs/tags/py-v1", 0, False),
                (f"{head}\trefs/tags/v1/nested", 0, False),
                (f"{head}\trefs/tags/v1", 0, True),
                (f"{other}\trefs/tags/v1\n{head}\trefs/tags/v1^{{}}", 0, True),
                (f"{head}\trefs/tags/v1", 1, False),
            ]:
                with self.subTest(refs=refs, status=status):
                    output.write_text("")
                    subprocess.run(["bash", "-eo", "pipefail", "-c", command], cwd=root, check=True,
                                   env=dict(env, REFS=refs, STATUS=str(status)), capture_output=True)
                    self.assertEqual(output.read_text(), f"tagged={str(tagged).lower()}\n")

    def test_only_main_pushes_check_for_duplicate_builds(self):
        for name, roots in {
            "ci": ["changes", "result"],
            "server-artifacts": ["production-ui", "windows-validation"],
            "python-wheels": ["linux"],
            "node-packages": ["native", "client-server"],
            "jvm-bindings": ["natives"],
            "advisories": ["image", "scan"],
        }.items():
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
            with self.subTest(name=name):
                self.assertIn("if: github.event_name == 'push' && github.ref == 'refs/heads/main'\n",
                              jobs["release-tag"])
                self.assertIn("uses: ./.github/workflows/release-tag.yml", jobs["release-tag"])
                for job in roots:
                    self.assertRegex(jobs[job], r"    needs: \[?release-tag\b")
                    self.assertIn("needs.release-tag.outputs.tagged != 'true'", jobs[job])
                    # The lookup is skipped on every other event.
                    self.assertIn("always()" if job == "result" else "!cancelled()", jobs[job])
        self.assertNotIn("release-tag", (WORKFLOWS / "nix.yml").read_text())

    def test_only_binding_publishers_request_dependency_scans_without_images(self):
        for workflow in (PYTHON, NODE, JVM):
            scan = workflow.split("\n  advisories:\n")[1].split("\n  publish:\n")[0]
            self.assertIn("uses: ./.github/workflows/advisories.yml\n    with:\n      dependencies-only: true", scan)
        self.assertNotIn("dependencies-only", (WORKFLOWS / "release.yml").read_text())


class BindingWorkflows(unittest.TestCase):
    def test_each_workflow_covers_its_locked_workspace_crates(self):
        for binding, workflow in (("sparkles-ffi", JVM), ("sparkles-node", NODE), ("sparkles-py", PYTHON)):
            lock = tomllib.loads((ROOT / "crates" / binding / "Cargo.lock").read_text())
            push, pull_request = workflow.split("  pull_request:", 1)
            self.assertIn("paths: &paths", push)
            self.assertIn("paths: *paths", pull_request)
            for package in lock["package"]:
                crate = package["name"]
                if "source" not in package and (ROOT / "crates" / crate).is_dir():
                    with self.subTest(binding=binding, crate=crate):
                        self.assertIn(f"crates/{crate}/**", push)

    def test_jvm_and_node_cover_the_shared_binding_closure(self):
        config = tomllib.loads((ROOT / "mise.toml").read_text())
        deps = config["task_config"]["input_groups"]["binding-deps"]
        for crate in {path.split("/")[1] for path in deps if path.startswith("crates/")}:
            for workflow in (JVM, NODE):
                self.assertIn(f"crates/{crate}/**", workflow.split("  pull_request:")[0])

    def test_linux_artifact_archive_discards_commit_timestamps(self):
        script = (ROOT / "scripts/ci-linux-artifact.sh").read_text()
        self.assertIn("git -c safe.directory=/src -C /src archive HEAD | tar -xm\n", script)
        self.assertNotIn("archive HEAD | tar -x\n", script)

    def test_jvm_dev_and_release_keep_bindgen_separate(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copy(ROOT / "scripts/jvm-native.sh", root / "scripts")
            for name, command in [("mbx", 'echo "$*" >> calls'), ("target/debug/uniffi-bindgen", "exit 0")]:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(f"#!/bin/sh\n{command}\n")
                path.chmod(0o755)
            for profile in ("dev", "release"):
                env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", SPARKLES_JVM_LOCKED="1",
                           JVM_PROFILE=profile, SPARKLES_JVM_TEST_ALGORITHM_PROBE="1")
                subprocess.run(["bash", "scripts/jvm-native.sh"], cwd=root, env=env, check=True)
                calls = (root / "calls").read_text().splitlines()
                (root / "calls").unlink()
                self.assertEqual(len(calls), 2)
                self.assertIn("-p sparkles-ffi-bindgen", calls[0])
                self.assertNotIn("--features", calls[0])
                self.assertIn(f"-p sparkles-ffi --profile {profile} --lib", calls[1])
                self.assertIn("--features algorithm-test-probe", calls[1])
                self.assertNotIn("bindgen", calls[1])

    def test_jvm_consumers_use_generated_kotlin_from_linux(self):
        self.assertIn("matrix.platform == 'linux-x86_64'", JVM)
        self.assertIn("path: target/jvm/uniffi/", JVM)
        for job in ("jars", "compatibility"):
            block = JVM.split(f"\n  {job}:\n")[1].split("\n\n", 1)[0]
            self.assertIn("needs: natives", block)
            self.assertIn("name: jvm-kotlin, path: target/jvm/uniffi", block)
            self.assertNotIn("uniffi-bindgen", block)

    def test_jvm_publish_keeps_recovery_receipt_even_if_staging_fails(self):
        publish = JVM.split("\n  publish:\n", 1)[1].split("\n\n", 1)[0]
        stage, receipt = publish.split("run: python3 scripts/package_publish.py maven publish", 1)
        self.assertIn("pattern: 'central-deployment-*', path: receipts", stage)
        for variable in ("MAVEN_DEPLOYMENT_ID", "MAVEN_CONFIRMED_ABSENT"):
            self.assertIn(f"{variable}: ${{{{ vars.{variable} }}}}", stage)
        self.assertIn("actions/upload-artifact@", receipt)
        self.assertIn("if: always() && hashFiles('deployment.txt') != ''", receipt)
        self.assertIn("name: central-deployment-${{ github.run_attempt }}", receipt)
        self.assertIn("path: deployment.txt", receipt)

    def test_node_cache_is_exact_and_only_main_saves_a_tested_server(self):
        job = NODE.split("\n  client-server:\n")[1].split("\n  musl:\n")[0]
        self.assertNotIn("server-debug", job)
        self.assertNotIn("restore-keys", job)
        self.assertIn("if: env.NODE_PROFILE == 'dev'", job)
        self.assertIn("if: steps.server.outputs.cache-hit != 'true'", job.split("on a cache miss")[1])
        self.assertIn("mbx build --locked -p sparkles-server --bin sparkles\n", job)
        self.assertLess(job.index("Test Node 26"), job.index("actions/cache/save"))
        self.assertIn("github.event_name == 'push' && github.ref == 'refs/heads/main'",
                      job.split("actions/cache/save")[1])

    def test_server_key_reuses_js_and_prose_edits_but_detects_inputs_and_renames(self):
        command = NODE.split("id: inputs\n", 1)[1].split("run: |\n", 1)[1].split("      - uses:", 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", GITHUB_OUTPUT=str(root / "output"))
            for name in ("rustc", "ldd"):
                (root / name).write_text('#!/bin/sh\necho "fixture"\n')
                (root / name).chmod(0o755)

            def git(*args):
                subprocess.run(["git", *args], cwd=root, check=True, capture_output=True)

            def key():
                git("add", "crates", "js", "docs", "README.md")
                git("commit", "--allow-empty", "-m", "fixture")
                subprocess.run(["bash", "-euo", "pipefail", "-c", textwrap.dedent(command)],
                               cwd=root, env=env, check=True)
                return (root / "output").read_text().splitlines()[-1]

            git("init")
            (root / "crates").mkdir()
            (root / "js").mkdir()
            (root / "docs").mkdir()
            (root / "README.md").touch()
            (root / "crates/lib.rs").write_text("a")
            initial = key()
            (root / "js/client.ts").write_text("b")
            self.assertEqual(key(), initial)
            (root / "docs/USAGE.md").write_text("usage")
            (root / "README.md").write_text("readme")
            self.assertEqual(key(), initial)
            (root / "docs/openapi.json").write_text("{}")
            api = key()
            self.assertNotEqual(api, initial)
            (root / "crates/lib.rs").rename(root / "crates/main.rs")
            renamed = key()
            self.assertNotEqual(renamed, api)
            (root / "rustc").write_text("#!/bin/sh\necho newer\n")
            self.assertNotEqual(key(), renamed)

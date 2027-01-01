"""Check native build reuse without building the bindings."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import tempfile
import textwrap
import tomllib
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
JVM = (WORKFLOWS / "jvm-bindings.yml").read_text()
NODE = (WORKFLOWS / "node-packages.yml").read_text()
PYTHON = (WORKFLOWS / "python-wheels.yml").read_text()


class ReleaseTag(unittest.TestCase):
    head, other = "a" * 40, "b" * 40

    def lookup(self, refs, *, event="push", ref="refs/heads/main", runs=None,
               preflight=("success",), git_status=0, api_status=0):
        workflow = (WORKFLOWS / "release-tag.yml").read_text()
        self.assertIn("shell: python", workflow)
        command = textwrap.dedent(workflow.split("run: |\n", 1)[1])
        attempts = iter(preflight)

        def request(args, **kwargs):
            if args[0] == "git":
                self.assertEqual(args[-4:], ["ls-remote", "--tags", "https://example.invalid/owner/repo.git",
                                             "refs/tags/v*"])
                if git_status:
                    raise subprocess.CalledProcessError(git_status, args)
                return refs
            self.assertEqual(args[:2], ["gh", "api"])
            if api_status:
                raise subprocess.CalledProcessError(api_status, args)
            if args[2].startswith("repos/owner/repo/actions/runs/42/jobs?"):
                return json.dumps({"jobs": [{"name": "preflight", "conclusion": next(attempts)}]})
            self.assertEqual(args[2], f"repos/owner/repo/actions/workflows/release.yml/runs?event=push&head_sha={self.head}")
            return json.dumps({"workflow_runs": runs or []})

        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory, "lookup.py")
            script.write_text(command)
            output = Path(directory, "output")
            env = dict(GITHUB_SHA=self.head, GITHUB_EVENT_NAME=event, GITHUB_REF=ref,
                       GITHUB_SERVER_URL="https://example.invalid", GITHUB_REPOSITORY="owner/repo",
                       GITHUB_OUTPUT=str(output))
            with (mock.patch.dict(os.environ, env), mock.patch("time.sleep"), mock.patch("sys.stdout"),
                  mock.patch("subprocess.check_output", side_effect=request) as calls):
                runpy.run_path(str(script))
            if event != "push" or ref != "refs/heads/main":
                calls.assert_not_called()
            self.assertIn(output.read_text(), ("tagged=true\n", "tagged=false\n"))
            return output.read_text() == "tagged=true\n"

    def test_only_main_pushes_query_the_remote(self):
        for event, ref in [
            ("push", "refs/tags/v1.2.3"), ("push", "refs/heads/topic"),
            ("pull_request", "refs/pull/1/merge"), ("merge_group", "refs/heads/queue"),
            ("workflow_dispatch", "refs/heads/main"), ("schedule", "refs/heads/main"),
        ]:
            with self.subTest(event=event, ref=ref):
                self.assertFalse(self.lookup(f"{self.head}\trefs/tags/v1.2.3", event=event, ref=ref))

    def test_only_a_matching_release_can_replace_main(self):
        tag = "v1.2.3"
        refs = f"{self.head}\trefs/tags/{tag}"
        run = dict(id=42, event="push", head_branch=tag, head_sha=self.head, status="completed", conclusion="success")
        self.assertTrue(self.lookup(refs, runs=[run]))
        rc = "v0.1.2-rc.3"
        annotated = f"{self.other}\trefs/tags/{rc}\n{self.head}\trefs/tags/{rc}^{{}}"
        active = dict(run, head_branch=rc, status="in_progress", conclusion=None)
        self.assertTrue(self.lookup(annotated, runs=[active]))
        self.assertTrue(self.lookup(annotated, runs=[active], preflight=(None, "success")))
        for preflight in ((None, None), (None, "failure"), ("failure",), ("cancelled",)):
            self.assertFalse(self.lookup(annotated, runs=[active], preflight=preflight))
        for name in ("v1", "v1.2.3/other", "py-v1.2.3", "v1.02.3", "v1.2.3-rc.0", "v1.2.3-beta"):
            with self.subTest(name=name):
                self.assertFalse(self.lookup(f"{self.head}\trefs/tags/{name}", runs=[dict(run, head_branch=name)]))
        for override in (dict(head_sha=self.other), dict(head_branch=rc), dict(event="workflow_dispatch"),
                         dict(status="queued", conclusion=None), dict(conclusion="failure"),
                         dict(conclusion="cancelled"), dict(conclusion="skipped")):
            with self.subTest(override=override):
                self.assertFalse(self.lookup(refs, runs=[dict(run, **override)]))
        self.assertFalse(self.lookup(""))
        self.assertFalse(self.lookup(refs))
        self.assertFalse(self.lookup(f"{self.other}\trefs/tags/{tag}", runs=[run]))
        self.assertFalse(self.lookup(refs, runs=[run], git_status=1))
        self.assertFalse(self.lookup(refs, runs=[run], api_status=1))

    def test_release_tag_is_a_successful_ancestor_of_every_build_chain(self):
        # A skipped ancestor suppresses implicit success() even when an intermediate
        # job has its own status check. Follow needs all the way to the consumers.
        for name, roots, consumers in [
            ("ci", ["changes", "result"], ["checks", "rust", "clippy", "features", "result"]),
            ("server-artifacts", ["production-ui", "windows-validation"],
             ["collect", "images", "images-arm", "images-local", "images-local-arm"]),
            ("python-wheels", ["linux"], ["collect", "publish", "installed"]),
            ("node-packages", ["native", "client-server"], ["collect", "publish", "installed"]),
            ("jvm-bindings", ["natives"], ["jars", "compatibility", "staged", "publish"]),
            ("advisories", ["image", "scan"], ["scan"]),
        ]:
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", workflow.split("\njobs:\n")[1]))
            with self.subTest(name=name):
                lookup = jobs["release-tag"]
                self.assertNotIn("if:", lookup)
                self.assertIn("uses: ./.github/workflows/release-tag.yml", lookup)
                self.assertIn("actions: read", lookup)
                for job in roots:
                    self.assertRegex(jobs[job], r"    needs: \[?release-tag\b")
                    self.assertIn("needs.release-tag.outputs.tagged != 'true'", jobs[job])
                    self.assertIn("always()" if job == "result" else "!cancelled()", jobs[job])
                for job in consumers:
                    ancestors = set()
                    pending = [job]
                    while pending:
                        needs = re.search(r"(?m)^    needs: (.+)$", jobs[pending.pop()])
                        if needs:
                            parents = set(needs[1].strip("[]").split(", "))
                            pending.extend(parents - ancestors)
                            ancestors.update(parents)
                    self.assertIn("release-tag", ancestors, job)
                    self.assertTrue(ancestors.intersection(roots), job)
        self.assertNotIn("release-tag", (WORKFLOWS / "nix.yml").read_text())

    def test_only_binding_publishers_request_dependency_scans_without_images(self):
        for workflow in (PYTHON, NODE, JVM):
            scan = workflow.split("\n  advisories:\n")[1].split("\n  publish:\n")[0]
            self.assertIn("actions: read", scan)
            self.assertIn("uses: ./.github/workflows/advisories.yml\n    with:\n      dependencies-only: true", scan)
        release = (WORKFLOWS / "release.yml").read_text()
        self.assertNotIn("dependencies-only", release)
        for job in ("advisories", "candidates"):
            self.assertIn("actions: read", release.split(f"\n  {job}:\n")[1].split("\n\n")[0])


class NpmPublishFromRun(unittest.TestCase):
    jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", NODE.split("\njobs:\n")[1]))
    retry = jobs["publish-from-run"]

    def test_dispatch_reuses_candidates_without_builds(self):
        self.assertRegex(NODE, r"publish_from_run_id:\n        description: .*\n        type: string\n        default: ''")
        for job in ("native", "client-server", "musl", "collect"):
            self.assertRegex(self.jobs[job], r"(?m)^    if: .*&& inputs.publish_from_run_id == ''")
        for job in ("advisories", "publish"):
            self.assertIn("if: github.event_name == 'push' && github.ref_type == 'tag'", self.jobs[job])
        self.assertNotIn("needs:", self.retry)
        self.assertIn("github.event_name == 'workflow_dispatch' && inputs.publish_from_run_id != ''", self.retry)
        self.assertIn("(github.ref_type == 'tag' || github.ref == 'refs/heads/main') && vars.NPM_PUBLISH == 'true'",
                      self.retry)
        self.assertIn("environment: npm", self.retry)
        self.assertIn("group: publish-npm\n      cancel-in-progress: false\n      queue: max", self.retry)
        for permission in ("contents: read", "actions: read", "id-token: write",
                           "attestations: write", "artifact-metadata: write"):
            self.assertIn(permission, self.retry)

    def test_source_must_be_a_scanned_release_on_main_even_when_publication_failed(self):
        script = textwrap.dedent(self.retry.split("shell: python\n        run: |\n")[1].split("\n      - ")[0])
        sha = "a" * 40
        run = dict(path=".github/workflows/node-packages.yml", event="push", status="completed",
                   conclusion="failure", head_branch="v0.1.0", head_sha=sha)
        jobs = [{"name": name, "conclusion": "success"}
                for name in ("collect", "advisories / Scan shipped dependencies")]
        unified = dict(path=".github/workflows/release.yml", status="in_progress", conclusion=None)
        unified_jobs = [dict(jobs[0], name="node-packages / collect"), jobs[1], dict(jobs[0], name="release-ready")]
        endpoint = "repos/owner/repo/actions/runs/53035661987"
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory, "source.py")
            source.write_text(script)
            env = Path(directory, "env")

            def validate(run_id="53035661987", *, ancestor=True, source_jobs=jobs,
                         ref=("branch", "main"), **overrides):
                env.unlink(missing_ok=True)
                responses = [json.dumps(dict(run, **overrides)), sha + "\n",
                             # The required jobs can be on different pages.
                             json.dumps([{"jobs": [job]} for job in source_jobs])]
                with (mock.patch.dict(os.environ, RUN_ID=run_id, GITHUB_REPOSITORY="owner/repo", GITHUB_ENV=str(env),
                                      GITHUB_REF_TYPE=ref[0], GITHUB_REF_NAME=ref[1]),
                      mock.patch("subprocess.check_output", side_effect=responses) as query,
                      mock.patch("subprocess.run") as git):
                    if not ancestor:
                        git.side_effect = subprocess.CalledProcessError(1, "git merge-base")
                    runpy.run_path(str(source))
                    self.assertEqual(query.call_args_list, [
                        mock.call(["gh", "api", endpoint]),
                        mock.call(["git", "rev-parse", "--verify", "refs/tags/v0.1.0^{commit}"], text=True),
                        mock.call(["gh", "api", "--paginate", "--slurp", endpoint + "/jobs?per_page=100"]),
                    ])
                    git.assert_called_once_with(["git", "merge-base", "--is-ancestor", sha,
                                                 "refs/remotes/origin/main"], check=True)
                self.assertEqual(env.read_text(), f"RELEASE_TAG=v0.1.0\nSOURCE_SHA={sha}\n")

            validate()
            for status in ("in_progress", "completed"):
                for ref in (("tag", "v0.1.0"), ("branch", "main")):
                    validate(source_jobs=unified_jobs, ref=ref, **dict(unified, status=status))
            with self.assertRaisesRegex(SystemExit, "different tag"):
                validate(source_jobs=unified_jobs, ref=("tag", "v0.1.1"), **unified)
            # The job of another called workflow does not stand in for Node's own.
            for source_jobs in (jobs, [dict(jobs[0], name="python-wheels / collect"), *unified_jobs[1:]]):
                with self.assertRaisesRegex(SystemExit, "not passed: .*node-packages / collect"):
                    validate(source_jobs=source_jobs, **unified)
            # A failed chart or server candidate skips release-ready, and a manual dispatch can precede it.
            for job in unified_jobs:
                for conclusion in ("missing", "failure", "cancelled", "skipped", None):
                    with self.subTest(unified=job["name"], conclusion=conclusion):
                        source_jobs = [other for other in unified_jobs if other != job]
                        if conclusion != "missing":
                            source_jobs.append(dict(job, conclusion=conclusion))
                        with self.assertRaisesRegex(SystemExit, f"not passed: {job['name']}$"):
                            validate(source_jobs=source_jobs, **unified)
                        self.assertFalse(env.exists())
            with self.assertRaises(SystemExit):
                validate(source_jobs=unified_jobs, **dict(unified, status="queued"))
            for run_id in ("", "42/jobs", "-1", "123\n", "１２"):
                with self.subTest(run_id=run_id), self.assertRaisesRegex(SystemExit, "numeric"):
                    validate(run_id)
            for override in (dict(path=".github/workflows/other.yml"), dict(event="workflow_dispatch"),
                             dict(status="in_progress"), dict(head_branch="main"), dict(head_branch="node-v0.1.0"),
                             dict(head_sha="b" * 40)):
                with self.subTest(override=override), self.assertRaises(SystemExit):
                    validate(**override)
            for job in jobs:
                for conclusion in ("missing", "failure", "cancelled", "skipped", None):
                    with self.subTest(job=job["name"], conclusion=conclusion):
                        source_jobs = [other for other in jobs if other != job]
                        if conclusion != "missing":
                            source_jobs.append(dict(job, conclusion=conclusion))
                        with self.assertRaisesRegex(SystemExit, f"not passed: {job['name']}$"):
                            validate(source_jobs=source_jobs)
                        self.assertFalse(env.exists())
            with self.assertRaises(subprocess.CalledProcessError):
                validate(ancestor=False)
            self.assertFalse(env.exists())

    def test_check_download_publish_and_verify_use_the_release_tag(self):
        publisher = 'GITHUB_REF_NAME="$RELEASE_TAG" python3 scripts/package_publish.py npm '
        steps = [
            "fetch-depth: 0, persist-credentials: false",
            "RUN_ID: ${{ inputs.publish_from_run_id }}",
            'git restore --source="refs/tags/$RELEASE_TAG" -- Cargo.toml CHANGELOG.md',
            publisher + 'check >> "$GITHUB_OUTPUT"',
            "actions/download-artifact@", "name: npm-candidates", "run-id: ${{ inputs.publish_from_run_id }}",
            "github-token: ${{ github.token }}", "path: dist",
            'gh attestation verify "$file"',
            "(cd dist && sha256sum --check --strict SHA256SUMS)",
            "node-version: '24', registry-url: 'https://registry.npmjs.org'",
            "npm install --global npm@11.6.2", "NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}",
            publisher + "publish", publisher + "verify",
        ]
        positions = [self.retry.index(step) for step in steps]
        self.assertEqual(positions, sorted(positions))

    def test_retry_verifies_every_file_and_stops_on_a_bad_attestation(self):
        step, = [step for step in self.retry.split("\n      - ") if "gh attestation verify" in step]
        self.assertIn("GH_TOKEN: ${{ github.token }}", step)
        script = textwrap.dedent(step.split("run: |\n")[1])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "dist").mkdir()
            files = ["dist/SHA256SUMS", "dist/a.tgz", "dist/b.tgz"]
            for file in files:
                (root / file).touch()
            sha = "a" * 40
            env = dict(os.environ, GITHUB_REPOSITORY="owner/repo", SOURCE_SHA=sha, RELEASE_TAG="v0.1.0",
                       GITHUB_SHA="b" * 40, LC_ALL="C")
            stub = 'gh() { echo "$*"; [[ "$3" != "$REJECT" ]]; }\n'
            for reject, status, checked in (("", 0, files), ("dist/a.tgz", 1, files[:2])):
                with self.subTest(reject=reject):
                    result = subprocess.run(["bash", "-e", "-c", stub + script], cwd=root, text=True,
                                            capture_output=True, env=dict(env, REJECT=reject))
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertEqual(result.stdout.splitlines(), [
                        f"attestation verify {file} --repo owner/repo --source-digest {sha} "
                        "--signer-workflow owner/repo/.github/workflows/node-packages.yml --source-ref refs/tags/v0.1.0"
                        for file in checked
                    ])

    def test_installed_smokes_the_checked_version_after_either_publisher_succeeds(self):
        for publisher in ("publish", "publish-from-run"):
            job = self.jobs[publisher]
            self.assertIn("outputs:\n      version: ${{ steps.check.outputs.version }}", job)
            self.assertIn("id: check", job)
            self.assertIn('python3 scripts/package_publish.py npm check >> "$GITHUB_OUTPUT"', job)
        installed = self.jobs["installed"]
        self.assertIn("needs: [publish, publish-from-run]", installed)
        self.assertIn("if: ${{ !cancelled() && (needs.publish.result == 'success' || "
                      "needs.publish-from-run.result == 'success') }}", installed)
        self.assertIn("uses: ./.github/workflows/package-smoke.yml", installed)
        self.assertIn("registry: npm", installed)
        self.assertIn("version: ${{ needs.publish.outputs.version || needs.publish-from-run.outputs.version }}", installed)


class PypiPublishFromRun(unittest.TestCase):
    jobs = dict(re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", PYTHON.split("\njobs:\n")[1]))
    release = jobs["publish-from-run"]

    def test_dispatch_at_the_tag_reuses_candidates_without_builds(self):
        self.assertRegex(PYTHON, r"publish_from_run_id:\n        description: .*\n        type: string\n        default: ''")
        for job in ("linux", "desktop", "sdist", "collect"):
            self.assertRegex(self.jobs[job], r"(?m)^    if: .*&& inputs.publish_from_run_id == ''")
        self.assertNotIn("needs:", self.release)
        self.assertIn("github.event_name == 'workflow_dispatch' && inputs.publish_from_run_id != ''", self.release)
        self.assertIn("github.ref_type == 'tag' && vars.PYPI_PUBLISH == 'true'", self.release)
        self.assertIn("environment: pypi", self.release)
        self.assertIn("group: publish-pypi\n      cancel-in-progress: false\n      queue: max", self.release)
        steps = ["Validate the release run", "- *check\n", "name: pypi-candidates",
                 "run-id: ${{ inputs.publish_from_run_id }}", 'gh attestation verify "$file"',
                 "- *checksums\n", "- *plan\n", "- *upload\n", "- *verify\n"]
        positions = [self.release.index(step) for step in steps]
        self.assertEqual(positions, sorted(positions))
        for publisher in ("publish", "publish-from-run"):
            self.assertIn("outputs:\n      version: ${{ steps.check.outputs.version }}", self.jobs[publisher])
        installed = self.jobs["installed"]
        self.assertIn("needs: [publish, publish-from-run]", installed)
        self.assertIn("if: ${{ !cancelled() && (needs.publish.result == 'success' || "
                      "needs.publish-from-run.result == 'success') }}", installed)
        self.assertIn("version: ${{ needs.publish.outputs.version || needs.publish-from-run.outputs.version }}", installed)

    @unittest.skipUnless(shutil.which("jq"), "jq is not installed")
    def test_source_must_be_the_release_run_of_this_tag(self):
        step, = [step for step in self.release.split("\n      - ") if "Validate the release run" in step]
        script = textwrap.dedent(step.split("run: |\n")[1])
        run = dict(path=".github/workflows/release.yml", event="push", head_branch="v0.1.0", head_sha="a" * 40)
        names = ["python-wheels / collect", "advisories / Scan shipped dependencies", "release-ready"]
        # Apply the workflow's own --jq filter to one job list per page.
        stub = """gh() {
          if [[ $2 != --paginate ]]; then cat api.json; return; fi
          [[ $3 == repos/owner/repo/actions/runs/42/jobs* && $4 == --jq ]] && jq -r "$5" pages.json
        }
        """
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def status(run_id="42", passed=names, conclusions={}, **overrides):
                (root / "api.json").write_text(json.dumps(dict(run, **overrides)))
                (root / "pages.json").write_text("\n".join(
                    json.dumps({"jobs": [{"name": name, "conclusion": conclusions.get(name, "success")}]})
                    for name in passed))
                env = dict(os.environ, GITHUB_REPOSITORY="owner/repo", GITHUB_REF_NAME="v0.1.0",
                           GITHUB_SHA="a" * 40, RUN_ID=run_id)
                return subprocess.run(["bash", "-e", "-c", textwrap.dedent(stub) + script], cwd=root, env=env,
                                      capture_output=True, text=True).returncode

            self.assertEqual(status(), 0)
            for run_id in ("", "42/jobs", "-1"):
                self.assertNotEqual(status(run_id), 0, run_id)
            for override in (dict(path=".github/workflows/python-wheels.yml"), dict(event="workflow_dispatch"),
                             dict(head_branch="v0.1.1"), dict(head_sha="b" * 40)):
                self.assertNotEqual(status(**override), 0, override)
            for passed in ([], *([other for other in names if other != name] for name in names),
                           ["node-packages / collect", *names[1:]]):
                self.assertNotEqual(status(passed=passed), 0, passed)
            # A failed chart or server candidate skips release-ready, and a manual dispatch can precede it.
            for name in names:
                for conclusion in ("failure", "cancelled", "skipped", None):
                    with self.subTest(name=name, conclusion=conclusion):
                        self.assertNotEqual(status(conclusions={name: conclusion}), 0)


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

    def test_native_unit_tests_reuse_dev_builds_and_cover_release_platforms(self):
        ordinary = "github.ref_type != 'tag' && github.event_name != 'workflow_dispatch'"
        for workflow, job, profile, platforms in (
            (NODE, "native", "NODE_PROFILE",
             ["linux-x64", "linux-arm64", "darwin-arm64", "win32-x64-msvc", "win32-arm64-msvc"]),
            (JVM, "natives", "JVM_PROFILE",
             ["linux-x86_64", "linux-aarch64", "macos-aarch64", "windows-x86_64", "windows-aarch64"]),
        ):
            with self.subTest(job=job):
                self.assertIn(profile + ": ${{ " + ordinary + " && 'dev' || 'release' }}", workflow)
                native = re.split(r"\n  [\w-]+:\n", workflow.split(f"\n  {job}:\n")[1], maxsplit=1)[0]
                matrix = native.split("        platform: [")[1].split("    runs-on:")[0]
                included, excluded = matrix.split("]\n        exclude:\n")
                self.assertCountEqual(included.split(", "), platforms)
                narrow = ("github.ref_type != 'tag' && (github.event_name == 'push' || "
                          "github.event_name == 'pull_request')") if workflow == NODE else ordinary
                self.assertCountEqual(excluded.splitlines(), [
                    "          - platform: ${{ " + narrow + " && '" + platform + "' || 'none' }}"
                    for platform in platforms[1:]
                ])
                tests = [step for step in native.split("\n      - ") if "mbx test " in step]
                self.assertEqual(len(tests), 1)
                self.assertIn('--lib --profile "$TEST_PROFILE"', tests[0])
                if workflow == JVM:
                    self.assertNotIn("if:", tests[0])
                    self.assertIn("TEST_PROFILE: ${{ env.JVM_PROFILE == 'dev' && 'dev' || 'test' }}", tests[0])
                    self.assertIn("crates/sparkles-ffi/Cargo.toml --target-dir target -p sparkles-ffi", tests[0])
                    self.assertIn(":sparkles-jena:test :sparkles-jena:testUniffi :sample-java:build", tests[0])
                else:
                    self.assertIn("if: matrix.platform == 'linux-x64' || github.ref_type == 'tag' || "
                                  "(github.event_name != 'push' && github.event_name != 'pull_request')", tests[0])
                    self.assertIn("TEST_PROFILE: ${{ runner.os == 'Linux' && env.NODE_PROFILE == 'release' "
                                  "&& 'test' || env.NODE_PROFILE }}", tests[0])

    def test_node_engine_and_native_ci_run_rust_unit_tests(self):
        tasks = tomllib.loads((ROOT / "mise.toml").read_text())["tasks"]
        self.assertIn("node:test:engine", tasks["node:test"]["depends"])
        native = NODE.split("\n  native:\n")[1].split("\n  client-server:\n")[0]
        command = "mbx test --locked --manifest-path crates/sparkles-node/Cargo.toml --target-dir target --lib"
        self.assertIn(command, tasks["node:test:engine"]["run"])
        target = '--target "$NODE_TARGET"'
        self.assertIn('echo "NODE_TARGET=$(rustc --print host-tuple)" >> "$GITHUB_ENV"', native)
        self.assertIn('if [ "$NODE_PROFILE" = release ]; then', native)
        self.assertIn(f"pnpm native {target}", native)
        self.assertIn(f"pnpm exec napi build {target}", native)
        self.assertIn(f'{command} --profile "$TEST_PROFILE" {target}', native)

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

"""Check hosted runner selection and exercise volume setup with simulated mounts."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
GUARD = ("(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name "
         "== github.repository) && vars.SPARKLES_RUNNER_LARGE || 'ubuntu-24.04'")
ARM_GUARD = ("(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name "
             "== github.repository) && vars.SPARKLES_RUNNER_ARM_LARGE || 'ubuntu-24.04-arm'")
# Release tags, published releases and manual runs that opt in.
RELEASE = ("!inputs.github-hosted && (github.event_name == 'release' || "
           "(github.event_name == 'push' && github.ref_type == 'tag') || "
           "(github.event_name == 'workflow_dispatch' && inputs.use_namespace_runners))")
NAMESPACE_ARCH_GUARD = (
    "runner.os == 'Linux' && runner.environment == 'self-hosted' && "
    "((runner.arch == 'X64' && startsWith(vars.SPARKLES_RUNNER_LARGE, 'namespace-profile-')) || "
    "(runner.arch == 'ARM64' && startsWith(vars.SPARKLES_RUNNER_ARM_LARGE, 'namespace-profile-')))"
)
HOSTED = "runner.environment == 'github-hosted'"


class HostedChecks(unittest.TestCase):

    def setUp(self):
        self.ci = (WORKFLOWS / "ci.yml").read_text()

    def test_clippy_saves_the_cache_family_it_restores(self):
        clippy = self.ci.split("\n  clippy:\n")[1].split("\n  rust:\n")[0]
        self.assertNotIn("tests-linux-amd64", clippy)
        self.assertIn("shared-key: clippy-linux-amd64\n", clippy)
        self.assertIn("save-if: ${{ github.ref == 'refs/heads/main' }}\n", clippy)
        restore, rest = clippy.split("actions/cache/restore@v4\n", 1)[1].split("Run Clippy\n", 1)
        self.assertIn("id: mbx-store\n", restore)
        prefix = re.search(r"restore-keys: (mbx-store-clippy-linux-amd64-mbx.*-)\n", restore)[1]
        self.assertIn("key: " + prefix + "${{ github.sha }}\n", restore)
        collect, save = rest.split("actions/cache/save@v4\n", 1)
        self.assertIn("if: github.ref == 'refs/heads/main'\n        run: mbx gc\n", collect)
        self.assertIn("if: github.ref == 'refs/heads/main' && steps.mbx-store.outputs.cache-hit != 'true'\n", save)
        self.assertIn("path: *test-store\n", save)
        self.assertIn("key: ${{ steps.mbx-store.outputs.cache-primary-key }}\n", save)
        prune = self.ci.split("\n  prune-caches:\n")[1]
        self.assertIn("needs.clippy.result != 'skipped'", prune)

    def test_checks_runs_the_homebrew_and_website_tests(self):
        checks = self.ci.split("\n  checks:\n")[1].split("\n  clippy:\n")[0]
        for command in ("python3 -m unittest scripts/test_homebrew_tap.py", "pnpm -C website test"):
            self.assertIn(f"        if: ${{{{ !cancelled() }}}}\n        run: {command}\n", checks)
        self.assertLess(checks.index("pnpm --dir website install --frozen-lockfile"),
                        checks.index("pnpm -C website test"))

    def test_macos_desktop_tests_use_the_release_profile_on_tags_only(self):
        desktop = (WORKFLOWS / "desktop.yml").read_text()
        macos = desktop.split("\n  bundle-macos:\n")[1].split("\n  bundle:\n")[0]
        self.assertIn("TEST_PROFILE: ${{ github.ref_type == 'tag' && 'release' || 'dev' }}\n", macos)
        self.assertIn('run: mbx test --locked --profile "$TEST_PROFILE" --features tauri/custom-protocol\n', macos)
        # Every run still builds the release bundle that it uploads.
        self.assertIn("pnpm -C desktop build --runner mbx --ci -- --locked\n", macos)
        self.assertNotIn("--debug", macos)


class RunnerPolicy(unittest.TestCase):
    def test_merge_groups_fall_back_to_github_even_when_a_large_runner_is_set(self):
        ci = (WORKFLOWS / "ci.yml").read_text()
        clippy = ci.split("\n  clippy:\n")[1].split("\n  rust:\n")[0]
        rust = ci.split("\n  rust:\n")[1].split("\n  features:\n")[0]
        other_platforms = ci.split("\n  other-platforms:\n")[1].split("\n  result:\n")[0]
        self.assertIn("runs-on: ubuntu-24.04\n", clippy)
        self.assertNotIn("SPARKLES_RUNNER", clippy)
        self.assertNotIn("namespace", clippy)
        self.assertIn("runs-on: ${{ !inputs.github-hosted && github.event_name != 'merge_group' && "
                      + GUARD + " }}", rust)
        self.assertIn("runs-on: ${{ matrix.platform == 'macos-arm64' && 'macos-15' || "
                      "!inputs.github-hosted && github.event_name != 'merge_group' && "
                      + ARM_GUARD + " }}", other_platforms)

    def test_windows_routing_is_opt_in_for_x64_and_keeps_the_hosted_override(self):
        guard = ("!inputs.github-hosted && (github.event_name != 'pull_request' || "
                 "github.event.pull_request.head.repo.full_name == github.repository) && "
                 "vars.SPARKLES_RUNNER_WINDOWS || 'windows-2025'")
        for name, condition, arm in [
            ("jvm-bindings", "matrix.platform == 'windows-x86_64'", "'windows-aarch64' && 'windows-11-arm'"),
            ("node-packages", "matrix.platform == 'win32-x64-msvc'", "'win32-arm64-msvc' && 'windows-11-arm'"),
            ("python-wheels", "matrix.runner == 'windows-2025'", "windows-2025, windows-11-arm]"),
            ("desktop", "matrix.os == 'windows-latest'", None),
        ]:
            text = (WORKFLOWS / f"{name}.yml").read_text()
            line, = [line for line in text.splitlines() if "runs-on:" in line and "SPARKLES_RUNNER_WINDOWS" in line]
            self.assertIn(f"{condition} && ({guard})", line, name)
            self.assertNotIn("github.ref_type", line.split(condition, 1)[1].split("'windows-2025'", 1)[0])
            if arm:
                self.assertIn(arm, text)
        storage = (WORKFLOWS / "windows-storage.yml").read_text()
        self.assertIn("workflow_dispatch:\n    inputs:\n      github-hosted:", storage)
        self.assertIn("runs-on: &windows-runner ${{ " + guard + " }}", storage)
        self.assertIn("runs-on: *windows-runner", storage.split("  test-storage:")[1])
        server = (WORKFLOWS / "server-artifacts.yml").read_text()
        self.assertIn("target: x86_64-pc-windows-msvc\n            runner: &windows-runner ${{ " + guard + " }}", server)
        self.assertIn("windows-validation:\n    runs-on: *windows-runner", server)
        self.assertEqual(server.count("SPARKLES_WINDOWS_BUILDER: *windows-runner"), 2)
        # Release tags keep the configured label, and manual release runs use the default.
        release = (WORKFLOWS / "release.yml").read_text()
        self.assertEqual(re.findall(r"github-hosted.*", release),
                         ["github-hosted: ${{ github.event_name == 'workflow_dispatch' }}"])

    def test_large_runners_and_rust_cache_actions_are_mutually_exclusive(self):
        for name, expected in (("ci", 1), ("server-artifacts", 1), ("jvm-bindings", 1),
                               ("node-packages", 3), ("python-wheels", 1), ("desktop", 1)):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            if name != "ci":
                self.assertIn("      - 'scripts/ci-rust-volume.sh'", text)
                self.assertRegex(text, r"  workflow_dispatch:\n    inputs:\n      use_namespace_runners:\n"
                                 r"        description: [^\n]+\n        type: boolean\n        default: false\n")
            large = [line for line in text.splitlines() if "runs-on:" in line and "SPARKLES_RUNNER_LARGE" in line]
            self.assertEqual(len(large), expected, name)
            for line in large:
                if name == "ci":
                    self.assertIn(GUARD, line)
                else:
                    self.assertIn(RELEASE + " && vars.SPARKLES_RUNNER_LARGE || 'ubuntu-24.04'", line)
            arm_expected = {
                "ci": 1,
                "server-artifacts": 1,
                "jvm-bindings": 1,
                "node-packages": 2,
                "python-wheels": 1,
                "desktop": 0,
            }[name]
            arm = [line for line in text.splitlines() if "runs-on:" in line and "SPARKLES_RUNNER_ARM_LARGE" in line]
            self.assertEqual(len(arm), arm_expected, name)
            for line in arm:
                if name == "ci":
                    self.assertIn(ARM_GUARD, line)
                else:
                    self.assertIn(RELEASE + " && vars.SPARKLES_RUNNER_ARM_LARGE || 'ubuntu-24.04-arm'", line)
            if name.endswith(("packages", "bindings", "wheels")):
                small = [line for line in text.splitlines()
                         if "runs-on:" in line and re.search(r"vars\.SPARKLES_RUNNER\b", line)]
                small_jobs = {"jvm-bindings": ("jars", "compatibility"),
                              "node-packages": (), "python-wheels": ("sdist",)}[name]
                self.assertEqual(len(small), len(small_jobs), name)
                small_guard = RELEASE + " && vars.SPARKLES_RUNNER || 'ubuntu-24.04'"
                for job in small_jobs:
                    block = re.split(r"\n  [a-z][a-z-]+:\n", text.split(f"\n  {job}:\n", 1)[1], maxsplit=1)[0]
                    self.assertIn(f"\n    runs-on: ${{{{ {small_guard} }}}}\n",
                                  block, f"{name}:{job}")
                hosted_jobs = (("publish", "attest", "prune-caches") if name == "jvm-bindings"
                               else ("collect", "attest", "prune-caches"))
                for job in hosted_jobs:
                    block = re.split(r"\n  [a-z][a-z-]+:\n", text.split(f"\n  {job}:\n", 1)[1], maxsplit=1)[0]
                    self.assertIn("\n    runs-on: ubuntu-24.04\n", block, f"{name}:{job}")
            if name == "desktop":
                for job in ("publish-cask", "publish-desktop-assets"):
                    block = re.split(r"\n  [a-z][a-z-]+:\n", text.split(f"\n  {job}:\n", 1)[1], maxsplit=1)[0]
                    self.assertIn("\n    runs-on: ubuntu-24.04\n", block, f"{name}:{job}")
            for block in re.split(r"^  [a-z][a-z-]+:$", text, flags=re.M):
                if "scripts/ci-rust-volume.sh " not in block:
                    continue
                if "setup-rust-toolchain@" in block:
                    self.assertLess(block.index("scripts/ci-rust-volume.sh "), block.index("setup-rust-toolchain@"))
                for step in block.split("\n      - "):
                    if "scripts/ci-rust-volume.sh ci-cleanup" in step:
                        self.assertEqual(name, "ci")
                        self.assertIn("!cancelled() && env.SPARKLES_CI_VOLUME_JOB != ''", step)
                        self.assertLess(block.index("run: mbx gc"), block.index("run: scripts/ci-rust-volume.sh ci-cleanup"))
                    elif "scripts/ci-rust-volume.sh " in step:
                        if ((name == "server-artifacts" and "scripts/ci-rust-volume.sh server-musl" in step)
                                or (name == "python-wheels" and "scripts/ci-rust-volume.sh python-" in step)
                                or (name == "node-packages" and re.search(r"scripts/ci-rust-volume\.sh node(-musl)?\b", step))
                                or (name == "jvm-bindings" and "scripts/ci-rust-volume.sh jvm" in step)):
                            self.assertIn(NAMESPACE_ARCH_GUARD, step, name)
                        elif name == "ci" and "SPARKLES_RUNNER_ARM_LARGE" in block:
                            self.assertIn("runner.os == 'Linux' && runner.arch == 'ARM64'", step)
                            self.assertIn("runner.environment == 'self-hosted'", step)
                            self.assertIn("startsWith(vars.SPARKLES_RUNNER_ARM_LARGE, 'namespace-profile-')", step)
                        else:
                            runner = "SPARKLES_RUNNER" if "ci-rust-volume.sh sdist" in step else "SPARKLES_RUNNER_LARGE"
                            self.assertIn("runner.os == 'Linux' && runner.arch == 'X64'", step)
                            self.assertIn("runner.environment == 'self-hosted'", step)
                            self.assertIn(f"startsWith(vars.{runner}, 'namespace-profile-')", step)
                    if re.search("uses: (Swatinem/rust-cache|actions/cache/(restore|save))@", step):
                        self.assertIn(HOSTED, step, name)
        ci = (WORKFLOWS / "ci.yml").read_text()
        self.assertEqual(ci.count("run: scripts/ci-rust-volume.sh ci-cleanup"), 2)
        self.assertEqual(ci.count("vars.SPARKLES_RUNNER_LARGE"), 3)
        self.assertEqual(ci.count("vars.SPARKLES_RUNNER_ARM_LARGE"), 3)
        self.assertEqual(ci.count("vars.SPARKLES_RUNNER"), 6)
        self.assertIn('tools=$SPARKLES_NVME/nextest/$NEXTEST_VERSION', ci)
        self.assertIn("steps.nextest.outputs.warm != 'true'", ci)
        other_platforms = ci.split("\n  other-platforms:\n")[1].split("\n  result:\n")[0]
        self.assertIn("id: boxington", other_platforms)
        self.assertIn("empty-volume-fallback: false", other_platforms)
        self.assertIn("name: Collect the Namespace mbx cache", other_platforms)
        self.assertIn("if: ${{ !cancelled() && env.SPARKLES_NVME != '' && steps.boxington.outcome == 'success' }}",
                      other_platforms)
        self.assertIn("MBX_GC_MAX_SIZE: 35GiB", other_platforms)
        self.assertIn("MBX_GC_MAX_TOTAL_SIZE: 40GiB", other_platforms)
        self.assertIn("run: mbx gc", other_platforms)
        self.assertIn("name: Remove swap\n        if: ${{ always() && env.CI_SWAP != '' }}\n        run: *remove-swap",
                      other_platforms)
        desktop = (WORKFLOWS / "desktop.yml").read_text()
        desktop_bundle = desktop.split("\n  bundle:\n", 1)[1].split("\n  publish-cask:\n", 1)[0]
        self.assertIn("CARGO_BUILD_JOBS: ${{ matrix.os == 'ubuntu-24.04' && " + RELEASE
                      + " && vars.SPARKLES_RUNNER_LARGE && 'default' || '2' }}", desktop_bundle)
        self.assertIn("id: boxington", desktop_bundle)
        self.assertIn("empty-volume-fallback: false", desktop_bundle)
        self.assertIn("name: Collect the Namespace mbx cache", desktop_bundle)
        self.assertIn("if: ${{ !cancelled() && env.SPARKLES_NVME != '' && steps.boxington.outcome == 'success' }}",
                      desktop_bundle)
        self.assertIn("MBX_GC_MAX_SIZE: 35GiB", desktop_bundle)
        self.assertIn("MBX_GC_MAX_TOTAL_SIZE: 40GiB", desktop_bundle)
        self.assertIn("run: mbx gc", desktop_bundle)
        self.assertIn("os: [ubuntu-24.04, windows-latest]", desktop_bundle)
        self.assertIn("name: sparkles-desktop-${{ matrix.os }}", desktop_bundle)
        self.assertIn("rm -rf desktop/src-tauri/target/release/bundle", desktop_bundle)
        self.assertLess(desktop_bundle.index("rm -rf desktop/src-tauri/target/release/bundle"),
                        desktop_bundle.index("pnpm -C desktop build"))
        self.assertIn("name: sparkles-desktop-ubuntu-24.04",
                      desktop.split("\n  publish-desktop-assets:\n", 1)[1])
        server = (WORKFLOWS / "server-artifacts.yml").read_text()
        self.assertIn("&& '--volume /cache:/cache --volume /gitmirror:/gitmirror' || ''", server)
        self.assertIn("NSC_GIT_MIRROR: ${{ env.NSC_GIT_MIRROR }}", server)
        self.assertEqual(server.count("runs-on: *builder-runner"), 1)
        self.assertIn("runs-on: &arm-builder-runner ${{ " + RELEASE
                      + " && vars.SPARKLES_RUNNER_ARM_LARGE || 'ubuntu-24.04-arm' }}", server)
        self.assertEqual(server.count("runs-on: *arm-builder-runner"), 1)
        self.assertLess(server.index("scripts/ci-rust-volume.sh server-gnu"), server.index("*builder-rust"))
        server_build = server.split("\n  build:\n", 1)[1].split("\n  linux:\n", 1)[0]
        for block in (server_build, desktop_bundle):
            gc = block.split("name: Collect the Namespace mbx cache\n", 1)[1]
            self.assertIn("env.SPARKLES_NVME != '' && steps.boxington.outcome == 'success'", gc)
            self.assertIn("MBX_GC_MAX_SIZE: 35GiB\n          MBX_GC_MAX_TOTAL_SIZE: 40GiB\n        run: mbx gc\n", gc)

    def test_boxington_never_sees_the_default_job_count(self):
        # Boxington 2.5.1 neither opens a session nor fills its store when the variable is
        # `default`, so each job that selects the value resolves it before the first build.
        seen = []
        for path in sorted(WORKFLOWS.glob("*.yml")):
            for block in re.split(r"^  [\w-]+:$", path.read_text(), flags=re.M):
                if not re.search(r"CARGO_BUILD_JOBS: .*'default'", block):
                    continue
                seen.append(path.stem)
                step, = [step for step in block.split("\n      - ") if "if: env.CARGO_BUILD_JOBS == 'default'" in step]
                for build in ("mise run ", "mbx ", "pnpm -C desktop build", "build-fmt-wasm.sh"):
                    found = re.search(rf"^ +(?:- )?run: {re.escape(build)}|^ +{re.escape(build)}", block, re.M)
                    if found:
                        self.assertLess(block.index(step), found.start(), path.name)
                with tempfile.TemporaryDirectory() as directory:
                    env = dict(os.environ, GITHUB_ENV=f"{directory}/env")
                    script = re.search(r"^        run: (.*)$", step, re.M)[1]
                    subprocess.run(["bash", "-euc", script], check=True, env=env)
                    self.assertRegex(Path(directory, "env").read_text(), r"\ACARGO_BUILD_JOBS=[1-9]\d*\n\Z")
        self.assertEqual(seen, ["desktop", "server-artifacts"])

    def test_namespace_checkout_and_fallback(self):
        for name, uses in (("ci", 2), ("server-artifacts", 2), ("jvm-bindings", 3),
                           ("node-packages", 3), ("python-wheels", 2), ("desktop", 1)):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            with self.subTest(workflow=name):
                self.assertIn("if: steps.namespace.outputs.mirror == 'true'\n"
                              "        uses: namespacelabs/nscloud-checkout-action@"
                              "c79409f8642d7fca9c1169a97f84d7ada5de1f9e # v9.0.2\n"
                              "        with: {persist-credentials: false", text)
                self.assertIn("if: steps.namespace.outputs.mirror != 'true'\n"
                              "        uses: actions/checkout@"
                              "fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5.1.0", text)
                self.assertEqual(text.count("*mirror-checkout\n      - *github-checkout"), uses - 1)
                self.assertNotIn("namespace-actions/", text)
                if name != "ci":
                    self.assertIn("dissociate: true", text)
                for block in re.split(r"^  [\w-]+:$", text, flags=re.M):
                    if "id: namespace" not in block:
                        continue
                    if ("SPARKLES_RUNNER_ARM_LARGE" in block and "SPARKLES_RUNNER_LARGE" in block):
                        self.assertIn(f"id: namespace\n        if: {NAMESPACE_ARCH_GUARD}", block)
                    elif "SPARKLES_RUNNER_ARM_LARGE" in block:
                        self.assertIn("id: namespace\n        if: runner.os == 'Linux' && runner.arch == 'ARM64' && "
                                      "runner.environment == 'self-hosted' && startsWith(vars.SPARKLES_RUNNER_ARM_LARGE, 'namespace-profile-')",
                                      block)
                    else:
                        runner = "SPARKLES_RUNNER_LARGE" if "SPARKLES_RUNNER_LARGE" in block else "SPARKLES_RUNNER"
                        self.assertIn("id: namespace\n        if: runner.os == 'Linux' && runner.arch == 'X64' && "
                                      f"runner.environment == 'self-hosted' && startsWith(vars.{runner}, 'namespace-profile-')",
                                      block)

    def test_mirror_and_cache_volume_are_independent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            output = root / "output"
            mountpoint = root / "mountpoint"
            mountpoint.write_text('#!/bin/sh\ntest "$2" = "$MOUNTED"\n')
            mountpoint.chmod(0o755)
            for name in ("ci", "jvm-bindings", "node-packages", "python-wheels", "server-artifacts", "desktop"):
                text = (WORKFLOWS / f"{name}.yml").read_text()
                step = text.split("id: namespace\n", 1)[1].split("\n      - ", 1)[0]
                script = step.split("|\n", 1)[1]
                for mirror in ("", directory):
                    for volume in ("", str(root / "unmounted"), directory):
                        with self.subTest(workflow=name, mirror=mirror, volume=volume):
                            output.write_text("")
                            env = dict(os.environ, PATH=f"{directory}:{os.environ['PATH']}", MOUNTED=directory,
                                       NSC_GIT_MIRROR=mirror, NSC_CACHE_PATH=volume, GITHUB_OUTPUT=str(output))
                            subprocess.run(["bash", "-euc", script], check=True, env=env)
                            lines = output.read_text().splitlines()
                            self.assertEqual("mirror=true" in lines, bool(mirror))
                            self.assertEqual("volume=true" in lines, volume == directory and name != "server-artifacts")

    def test_namespace_cache_presets_and_remote_cache_exclusions(self):
        for name, mode, count in (("ci", None, 1), ("jvm-bindings", "gradle", 1),
                                  ("node-packages", "pnpm", 2), ("python-wheels", "python", 2)):
            text = (WORKFLOWS / f"{name}.yml").read_text()
            steps = [s for s in text.split("\n      - ") if "nscloud-cache-action@" in s]
            self.assertEqual(len(steps), count, name)
            for step in steps:
                self.assertIn("namespacelabs/nscloud-cache-action@1124a6f3ce44e5cf84cc22111530961f4d2a15f9 # v1.7.0", step)
                self.assertIn("steps.namespace.outputs.volume == 'true'", step)
                if mode:
                    self.assertIn(f"cache: {mode}", step)
                else:
                    self.assertIn("format('{0}/.cache', github.workspace) || runner.temp }}/apache-jena-", step)
                    self.assertEqual(text.count("JENA_HOME: *jena-home"), 2)
            if mode == "gradle":
                self.assertIn("cache-disabled: ${{ steps.namespace.outputs.volume == 'true' || env.SPARKLES_NVME != '' }}", text)
            if mode == "pnpm":
                # The addon job also builds on macOS, whose volume sets SPARKLES_NVME before this step.
                for guard in ("", " && env.SPARKLES_NVME == ''"):
                    self.assertEqual(text.count(
                        f"cache: ${{{{ steps.namespace.outputs.volume != 'true'{guard} && 'pnpm' || '' }}}}"), 1)
            if mode is None:
                self.assertIn("steps.namespace.outputs.volume != 'true'", text.split("id: jena\n")[1].split("with:")[0])

    def test_jena_volume_retries_an_incomplete_download_and_reuses_a_complete_one(self):
        ci = (WORKFLOWS / "ci.yml").read_text()
        script = ci.split("name: Download Apache Jena", 1)[1].split("run: |\n", 1)[1].split("\n      - ", 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "apache-jena-test").mkdir()
            curl = root / "curl"
            curl.write_text('#!/bin/sh\necho download >> calls\nexit "$STATUS"\n')
            curl.chmod(0o755)
            (root / "tar").write_text("#!/bin/sh\nexit 0\n")
            (root / "tar").chmod(0o755)
            for status in (1, 0, 0):
                env = dict(os.environ, PATH=f"{directory}:{os.environ['PATH']}", STATUS=str(status),
                           JENA_HOME=str(root / "apache-jena-test"), JENA_VERSION="test")
                result = subprocess.run(["bash", "-eo", "pipefail", "-c", script], cwd=root, env=env)
                self.assertEqual(result.returncode, status)
            self.assertEqual((root / "calls").read_text().splitlines(), ["download", "download"])

    def test_no_mount_leaves_the_environment_alone(self):
        self.assertEqual(self.setup_volume("ci", mounted=False), ({}, []))

    def run_volume(self, root, scope, mounted=True, **extra):
        sudo = """case "$1" in
          install) mkdir -p "${!#}" ;;
          mount) echo "$*" >> calls ;;
          rm|rmdir) exec "$@" ;;
          *) exit 1 ;;
        esac"""
        # Exercise both sides of the real size checks without allocating GiBs.
        du = '''path=${!#}
        size=$path/size-gib
        [[ -f $size ]] || size=$path/debug/incremental/size-gib
        if [[ $2 == -BG && -f $size ]]; then
          printf '%sG\\t%s\\n' "$(< "$size")" "$path"
        else
          exec "$REAL_DU" "$@"
        fi'''
        for name, command in (("mountpoint", "exit 0" if mounted else "exit 1"),
                              ("sudo", sudo), ("du", du)):
            tool = root / name
            tool.write_text("#!/bin/bash\n" + command + "\n")
            tool.chmod(0o755)
        for path in ("env", "path", "calls"):
            (root / path).write_text("")
        env = dict(os.environ, NSC_CACHE_PATH=str(root), SPARKLES_CI_TEST_VOLUME=str(root),
                   PATH=f"{root}:{os.environ['PATH']}",
                   REAL_DU=shutil.which("du"), GITHUB_ENV=str(root / "env"), GITHUB_PATH=str(root / "path"))
        result = subprocess.run(["bash", ROOT / "scripts/ci-rust-volume.sh", scope], cwd=root, env=env | extra,
                                check=True, capture_output=True, text=True, timeout=10)
        values = dict(line.split("=", 1) for line in (root / "env").read_text().splitlines())
        return values, (root / "calls").read_text().splitlines(), result.stdout

    def setup_volume(self, scope, mounted=True):
        with tempfile.TemporaryDirectory() as directory:
            values, calls, _ = self.run_volume(Path(directory), scope, mounted)
            return values, calls

    @staticmethod
    def age_tree(root, days=8):
        timestamp = time.time() - days * 86400
        for path in [root, *root.rglob("*")]:
            os.utime(path, (timestamp, timestamp), follow_symlinks=False)

    def test_production_rejects_other_mounts_and_tests_reject_volume_aliases(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            alias = root / "alias"
            alias.symlink_to(root)
            nested = alias / "volume"
            nested.mkdir()
            for volume, allowed in ((directory, ""), (str(alias), str(alias)), (str(nested), str(nested))):
                with self.subTest(volume=volume):
                    values, calls, _ = self.run_volume(root, "ci", NSC_CACHE_PATH=volume,
                                                       SPARKLES_CI_TEST_VOLUME=allowed)
                    self.assertEqual((values, calls), ({}, []))
                    self.assertEqual(list(Path(volume).glob("sparkles-*")), [])

    def test_refuses_bind_sources_linked_to_another_scope(self):
        for scope, source in (("jvm", "target"), ("python-manylinux", "wheel"), ("desktop", "desktop-target")):
            with self.subTest(scope=scope), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                other = root / "sparkles-v2-node/target"
                other.mkdir(parents=True)
                cache = root / f"sparkles-v2-{scope}"
                cache.mkdir()
                (cache / source).symlink_to(other)
                values, calls, _ = self.run_volume(root, scope)
                self.assertEqual((values, calls), ({}, []))

    def test_unregistered_legacy_jobs_keep_their_targets_and_downloads(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # An old checkout may be reading a warm cache without changing its mtime.
            legacy = ["sparkles-ci/target", "sparkles-ci/cargo/registry", "sparkles-ci/cargo/git",
                      "sparkles-jvm/target", "sparkles-jvm/cargo"]
            for name in legacy:
                (root / name).mkdir(parents=True)
                (root / name / "size-gib").write_text("25")
            self.age_tree(root)
            job, calls, _ = self.run_volume(root, "ci")
            cache = Path(job["SPARKLES_NVME"])
            self.assertEqual(calls, [f"mount --bind {cache}/target target"])
            self.assertEqual(job["CARGO_HOME"], str(cache / "cargo"))
            self.run_volume(root, "ci-cleanup", **job)
            for name in legacy:
                self.assertTrue((root / name / "size-gib").exists(), name)

    def test_seven_day_retention(self):
        for days in (6, 8):
            with self.subTest(days=days), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target = root / "sparkles-v2-jvm/target"
                target.mkdir(parents=True)
                self.age_tree(root, days)
                self.run_volume(root, "ci")
                self.assertEqual(target.exists(), days == 6)

    def test_ci_size_limits_and_post_cleanup_usage(self):
        for registry, git, target_size in ((4, 5, 24), (5, 4, 25)):
            downloads = {"registry": registry, "git": git}
            with self.subTest(downloads=downloads, target=target_size), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                job, _, _ = self.run_volume(root, "ci")
                cache = Path(job["SPARKLES_NVME"])
                target = cache / "target"
                (target / "size-gib").write_text(str(target_size))
                (target / "debug/incremental").mkdir(parents=True)
                for name, size in downloads.items():
                    path = cache / "cargo" / name
                    path.mkdir()
                    (path / "size-gib").write_text(str(size))
                _, _, output = self.run_volume(root, "ci-cleanup", **job)
                self.assertTrue(target.is_dir())
                self.assertEqual((target / "size-gib").exists(), target_size == 24)
                self.assertEqual((target / "debug/incremental").exists(), target_size == 24)
                sizes, report = output.split("Namespace Rust cache volume usage\n")
                self.assertIn(f"{target_size}G\t{target}\n", sizes)
                for name, size in downloads.items():
                    path = cache / "cargo" / name
                    self.assertEqual(path.exists(), size == 4)
                    self.assertEqual((path / "size-gib").exists(), size == 4)
                    self.assertIn(f"{size}G\t{path}\n", sizes)
                self.assertIn(f"\t{root}\n", report)

    def test_prunes_only_inactive_plain_caches_and_reports_usage(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stale = ["sparkles-v2-jvm/target", "sparkles-v2-jvm/release-jvm-gnu-old/rustup",
                     "sparkles-v2-python-manylinux/wheel/cargo", "sparkles-v2-desktop/desktop-target"]
            keep = ["sparkles-v2-ci/target", "sparkles-v2-jvm/mbx/targets/lease",
                    "sparkles-v2-jvm/release-jvm-gnu-old/mbx/targets/lease",
                    "sparkles-v2-python-manylinux/wheel/mbx/targets/lease",
                    "sparkles-v2-node/target", "sparkles-v2-unknown/target", "other/target"]
            for path in stale + keep:
                (root / path).mkdir(parents=True)
            (root / "sparkles-v2-node-musl").symlink_to(root / "other")
            (root / "sparkles-v2-jvm/release-link").symlink_to(root / "other")
            self.age_tree(root)
            # A recent write below an old scope also counts as activity.
            (root / "sparkles-v2-node/target").touch()
            _, _, output = self.run_volume(root, "ci")
            for path in stale:
                self.assertFalse((root / path).exists(), path)
            for path in keep:
                self.assertTrue((root / path).is_dir(), path)
            self.assertIn("Namespace Rust cache volume usage", output)
            self.assertIn(f"\t{root}\n", output)

    def test_opt_in_registration_protects_a_warm_target_without_writes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / "sparkles-v2-jvm/target"
            target.mkdir(parents=True)
            self.age_tree(root)
            self.run_volume(root, "jvm")
            self.run_volume(root, "ci")
            self.assertTrue(target.is_dir())

    def test_only_last_ci_job_trims_oversized_plain_caches(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first, _, _ = self.run_volume(root, "ci")
            second, _, _ = self.run_volume(root, "ci")
            cache = Path(first["SPARKLES_NVME"])
            for name in ("target/debug/incremental", "cargo/registry", "mbx/targets", "cargo/bin"):
                path = cache / name
                path.mkdir(parents=True, exist_ok=True)
                (path / "size-gib").write_text("25")
            (cache / "target/debug/deps").mkdir()
            (cache / "cargo/git").mkdir()
            self.run_volume(root, "ci-cleanup", **first)
            self.assertTrue((cache / "target/debug/incremental").exists())
            self.assertTrue((cache / "cargo/registry").exists())
            self.run_volume(root, "ci-cleanup", **second)
            self.assertFalse((cache / "target/debug/incremental").exists())
            self.assertFalse((cache / "cargo/registry").exists())
            for name in ("target/debug/deps", "cargo/git", "mbx/targets/size-gib", "cargo/bin/size-gib"):
                self.assertTrue((cache / name).exists(), name)

    def test_cancelled_job_expires_and_cleanup_keeps_mount_and_symlink_destinations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cancelled, _, _ = self.run_volume(root, "ci")
            os.utime(cancelled["SPARKLES_CI_VOLUME_JOB"], (1, 1))
            active, _, _ = self.run_volume(root, "ci")
            cache = Path(active["SPARKLES_NVME"])
            (cache / "target/size-gib").write_text("25")
            (cache / "mbx/incremental").mkdir()
            (cache / "target/debug").symlink_to(cache / "mbx")
            (cache / "cargo/git").symlink_to(cache / "mbx")
            (cache / "mbx/size-gib").write_text("25")
            self.run_volume(root, "ci-cleanup", **active)
            self.assertEqual(list((cache / "target").iterdir()), [])
            self.assertTrue((cache / "mbx/incremental").is_dir())
            self.assertTrue((cache / "mbx/size-gib").exists())
            self.assertTrue((cache / "cargo/git").is_symlink())

    def test_host_targets_and_toolchains_share_only_their_job_volume(self):
        for scope in ("ci", "jvm", "node", "client-server", "sdist", "server-gnu", "desktop"):
            values, calls = self.setup_volume(scope)
            base = values["SPARKLES_NVME"]
            self.assertTrue(base.endswith(f"/sparkles-v2-{scope}"))
            for var, leaf in (("RUSTUP_HOME", "rustup"), ("CARGO_HOME", "cargo"), ("MBX_CACHE_DIR", "mbx")):
                self.assertEqual(values[var], f"{base}/{leaf}")
            if scope == "server-gnu":
                expected = []
            elif scope == "desktop":
                expected = [f"mount --bind {base}/target target",
                            f"mount --bind {base}/desktop-target desktop/src-tauri/target"]
            else:
                expected = [f"mount --bind {base}/target target"]
            self.assertEqual(calls, expected)

    def test_desktop_volume_clears_stale_release_bundles(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stale = root / "desktop/src-tauri/target/release/bundle/deb/stale.deb"
            stale.parent.mkdir(parents=True)
            stale.write_text("old installer")
            self.run_volume(root, "desktop")
            self.assertFalse(stale.parent.parent.exists())

    def test_desktop_volume_refuses_redirected_release_or_bundle_paths(self):
        cases = (
            ("target-release-symlink", Path("desktop/src-tauri/target/release"), False),
            ("target-bundle-symlink", Path("desktop/src-tauri/target/release/bundle"), False),
            ("target-bundle-dangling", Path("desktop/src-tauri/target/release/bundle"), True),
            ("source-release-symlink", Path("sparkles-v2-desktop/desktop-target/release"), False),
            ("source-bundle-symlink", Path("sparkles-v2-desktop/desktop-target/release/bundle"), False),
            ("target-dir-symlink", Path("desktop/src-tauri/target"), False),
        )
        for name, rel_link, dangling in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                victim = root / "victim"
                keep = victim / "bundle/keep"
                keep.parent.mkdir(parents=True)
                keep.write_text("keep")
                link = root / rel_link
                link.parent.mkdir(parents=True, exist_ok=True)
                target = root / "missing" if dangling else (victim / "bundle" if rel_link.name == "bundle" else victim)
                link.symlink_to(target)
                sudo = """case "$1" in
                  install) mkdir -p "${!#}" ;;
                  mount) echo "$*" >> calls ;;
                  rm|rmdir) exec "$@" ;;
                  *) exit 1 ;;
                esac"""
                for tool_name, cmd in (("mountpoint", "exit 0"), ("sudo", sudo)):
                    tool = root / tool_name
                    tool.write_text("#!/bin/bash\n" + cmd + "\n")
                    tool.chmod(0o755)
                for path in ("env", "path", "calls"):
                    (root / path).write_text("")
                env = dict(os.environ, NSC_CACHE_PATH=str(root), SPARKLES_CI_TEST_VOLUME=str(root),
                           PATH=f"{root}:{os.environ['PATH']}",
                           GITHUB_ENV=str(root / "env"), GITHUB_PATH=str(root / "path"))
                result = subprocess.run(["bash", ROOT / "scripts/ci-rust-volume.sh", "desktop"],
                                        cwd=root, env=env, capture_output=True, text=True, timeout=10)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("::error::", result.stdout + result.stderr)
                self.assertTrue(keep.exists())
                self.assertTrue(link.is_symlink())

    def test_linux_release_action_refuses_redirected_cache_sources(self):
        action = (ROOT / ".github/actions/linux-release/action.yml").read_text()
        step1 = action.split("    - id: builder\n", 1)[1].split("      run: |\n", 1)[1].split("\n    # Only main", 1)[0]
        step1 = "\n".join(line[8:] for line in step1.splitlines())
        step3 = action.split("    - shell: bash\n", 1)[1].split("      run: |\n", 1)[1].split("\n    - if: always()", 1)[0]
        step3 = "\n".join(line[8:] for line in step3.splitlines())
        digest = re.search(r"image=node:24-alpine@sha256:([0-9a-f]{64})", action).group(1)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            nvme = root / "nvme"
            nvme.mkdir()
            outside = root / "outside"
            outside.mkdir()
            nvme_alias = root / "nvme-alias"
            nvme_alias.symlink_to(nvme)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            calls = root / "docker-calls"
            docker = bin_dir / "docker"
            docker.write_text(f'#!/bin/sh\necho "$@" >> "{calls}"\n')
            docker.chmod(0o755)
            output = root / "output"
            base_env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}", RUNNER_TEMP=str(root / "tmp"),
                            KIND="node", ABI="musl", TOOLCHAIN="tc1", GITHUB_OUTPUT=str(output))
            cache_dir = nvme / f"release-node-musl-{digest}-tc1"

            # Valid canonical volume creates the release directory.
            output.write_text("")
            subprocess.run(["bash", "-euo", "pipefail", "-c", step1],
                           env=base_env | {"SPARKLES_NVME": str(nvme)}, check=True, timeout=10)
            self.assertTrue(cache_dir.is_dir())
            self.assertIn(f"directory={cache_dir}", output.read_text().splitlines())

            # Step 1 rejects symlinked NVME, slash injection, symlinked directory, and dangling symlink.
            cache_dir.rmdir()
            for label, extra, setup in (
                ("nvme-symlink", {"SPARKLES_NVME": str(nvme_alias)}, None),
                ("kind-traversal", {"SPARKLES_NVME": str(nvme), "KIND": "../escape"}, None),
                ("cache-symlink", {"SPARKLES_NVME": str(nvme)}, lambda: cache_dir.symlink_to(outside)),
                ("cache-dangling", {"SPARKLES_NVME": str(nvme)}, lambda: cache_dir.symlink_to(root / "missing")),
            ):
                with self.subTest(step="builder", case=label):
                    if cache_dir.is_symlink() or cache_dir.exists():
                        cache_dir.unlink()
                    if setup:
                        setup()
                    output.write_text("")
                    env = base_env | extra
                    if label == "kind-traversal":
                        # Use a stub ci-linux-artifact.sh that returns a pinned image digest.
                        scripts_dir = root / "scripts"
                        scripts_dir.mkdir(exist_ok=True)
                        stub = scripts_dir / "ci-linux-artifact.sh"
                        stub.write_text(f'#!/bin/sh\necho "example@sha256:{digest}"\n')
                        stub.chmod(0o755)
                    res = subprocess.run(["bash", "-euo", "pipefail", "-c", step1],
                                         cwd=root, env=env, capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(res.returncode, 0, res.stdout + res.stderr)
                    self.assertIn("::error::", res.stdout + res.stderr)

            # Step 3 refuses redirected or out-of-volume bind sources without calling docker.
            if cache_dir.is_symlink():
                cache_dir.unlink()
            cache_dir.symlink_to(outside)
            for label, extra in (
                ("nvme-symlink", {"SPARKLES_NVME": str(nvme_alias), "SPARKLES_RELEASE_CACHE": str(nvme_alias / "x")}),
                ("outside-nvme", {"SPARKLES_NVME": str(nvme), "SPARKLES_RELEASE_CACHE": str(outside)}),
                ("nested-path", {"SPARKLES_NVME": str(nvme), "SPARKLES_RELEASE_CACHE": str(nvme / "a/b")}),
                ("cache-symlink", {"SPARKLES_NVME": str(nvme), "SPARKLES_RELEASE_CACHE": str(cache_dir)}),
            ):
                with self.subTest(step="docker", case=label):
                    calls.write_text("")
                    res = subprocess.run(["bash", "-euo", "pipefail", "-c", step3],
                                         env=base_env | {"IMAGE": f"node@sha256:{digest}"} | extra,
                                         capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(res.returncode, 0, res.stdout + res.stderr)
                    self.assertIn("::error::", res.stdout + res.stderr)
                    self.assertEqual(calls.read_text(), "")

            # Valid canonical directory invokes docker.
            cache_dir.unlink()
            cache_dir.mkdir()
            calls.write_text("")
            subprocess.run(["bash", "-euo", "pipefail", "-c", step3],
                           env=base_env | {"IMAGE": f"node@sha256:{digest}",
                                           "SPARKLES_NVME": str(nvme),
                                           "SPARKLES_RELEASE_CACHE": str(cache_dir)},
                           check=True, timeout=10)
            self.assertIn(f"-v {cache_dir}:/cache", calls.read_text())
            # The volume keeps a larger store than a GitHub cache entry.
            self.assertIn("-e MBX_GC_MAX_SIZE=35GiB -e MBX_GC_MAX_TOTAL_SIZE=40GiB", calls.read_text())
            calls.write_text("")
            subprocess.run(["bash", "-euo", "pipefail", "-c", step3],
                           env=base_env | {"IMAGE": f"node@sha256:{digest}", "SPARKLES_NVME": "",
                                           "SPARKLES_RELEASE_CACHE": str(root / "hosted")},
                           check=True, timeout=10)
            self.assertIn("ci-node-musl.sh", calls.read_text())
            self.assertNotIn("MBX_GC_MAX_SIZE", calls.read_text())
            self.assertIn('mbx gc --max-size "${MBX_GC_MAX_SIZE:-512MiB}"',
                          (ROOT / "scripts/ci-node-musl.sh").read_text())

    def run_macos_volume(self, root, scope="server", volume=None, mount=None, **extra):
        """Run the macOS script where df reports that VOLUME lives on MOUNT."""
        tools = root / "tools"
        tools.mkdir(exist_ok=True)
        volume = root / "My Cache" if volume is None else volume
        for name, command in (
                ("df", f"""if [[ $1 == -P ]]; then
                  printf 'Filesystem 512-blocks Used Available Capacity  Mounted on\\n'
                  printf '/dev/disk5s1 1000 120 880 12%%    %s\\n' '{mount or volume}'
                fi"""),
                ("sudo", '[[ $1 == install ]] || exit 1; exec "$@"'),
                ("rustup", 'echo "pinned ${0##*/}"'), ("cargo", "echo Homebrew cargo")):
            (tools / name).write_text("#!/bin/bash\n" + command + "\n")
            (tools / name).chmod(0o755)
        for path in ("env", "path"):
            (root / path).write_text("")
        env = dict(os.environ, NSC_CACHE_PATH=str(volume), PATH=f"{tools}:{os.environ['PATH']}",
                   GITHUB_ENV=str(root / "env"), GITHUB_PATH=str(root / "path"), RUNNER_TEMP=str(root)) | extra
        result = subprocess.run(["bash", ROOT / "scripts/ci-macos-volume.sh", scope], cwd=root, env=env,
                                capture_output=True, text=True, timeout=10)
        values = dict(line.split("=", 1) for line in (root / "env").read_text().splitlines())
        return values, (root / "path").read_text().splitlines(), result

    def test_macos_volume_holds_each_tool_cache_of_one_job(self):
        for scope in ("server", "desktop", "python", "node", "jvm"):
            with self.subTest(scope=scope), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                (root / "My Cache").mkdir()
                values, path, result = self.run_macos_volume(root, scope)
                self.assertEqual(result.returncode, 0, result.stderr)
                base = root / "My Cache" / f"sparkles-macos-v1-{scope}"
                self.assertEqual(values, {
                    "SPARKLES_NVME": str(base), "CARGO_HOME": f"{base}/cargo", "RUSTUP_HOME": f"{base}/rustup",
                    "MBX_CACHE_DIR": f"{base}/mbx", "npm_config_store_dir": f"{base}/pnpm",
                    "GRADLE_USER_HOME": f"{base}/gradle", "PIP_CACHE_DIR": f"{base}/pip",
                    "UV_CACHE_DIR": f"{base}/uv", "MBX_GC_MAX_SIZE": "35GiB", "MBX_GC_MAX_TOTAL_SIZE": "40GiB"})
                for name, value in values.items():
                    if not name.startswith("MBX_GC_"):
                        self.assertTrue(Path(value).is_dir(), value)
                self.assertEqual(path, [f"{root}/rustup-commands", f"{base}/cargo/bin"])
                # A warm volume keeps its contents.
                (base / "mbx/object").write_text("warm")
                self.assertEqual(self.run_macos_volume(root, scope)[0], values)
                self.assertEqual((base / "mbx/object").read_text(), "warm")

    def test_macos_build_falls_back_without_a_mounted_volume(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            plain = root / "My Cache"
            plain.mkdir()
            for label, options in (("system disk", {"mount": "/"}),
                                   ("missing", {"volume": root / "missing"}),
                                   ("root", {"volume": "/"}),
                                   ("relative", {"volume": "My Cache"}),
                                   ("unset", {"NSC_CACHE_PATH": ""})):
                with self.subTest(case=label):
                    values, path, result = self.run_macos_volume(root, **options)
                    self.assertEqual((result.returncode, values, path), (0, {}, [f"{root}/rustup-commands"]),
                                     result.stderr)
                    # Homebrew's cargo comes later on the path than rustup's.
                    search = f"{path[0]}:{root}/tools:{os.environ['PATH']}"
                    for tool in ("cargo", "rustc", "rustdoc"):
                        self.assertEqual(subprocess.run(["bash", "-c", tool], env=os.environ | {"PATH": search},
                                                        capture_output=True, text=True).stdout, f"pinned {tool}\n")
                    self.assertIn("::notice::No Namespace Cache Volume mounted", result.stdout)
                    self.assertEqual(list(plain.iterdir()), [])

    def test_macos_volume_skips_redirected_caches_and_unknown_scopes(self):
        for link in ("", "cargo", "cargo/bin", "mbx"):
            with self.subTest(link=link), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                victim = root / "victim"
                victim.mkdir()
                path = root / "My Cache/sparkles-macos-v1-server" / link
                path.parent.mkdir(parents=True)
                path.symlink_to(victim)
                values, _, result = self.run_macos_volume(root)
                self.assertEqual((result.returncode, values), (0, {}), result.stderr)
                self.assertIn("::warning::Skipping symlinked cache", result.stdout)
                self.assertEqual(list(victim.iterdir()), [])
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(self.run_macos_volume(Path(directory), "other")[2].returncode, 2)

    def test_container_scopes_keep_their_own_tools(self):
        for scope in ("server-musl", "node-musl", "python-manylinux", "python-musllinux"):
            values, calls = self.setup_volume(scope)
            base = values["SPARKLES_NVME"]
            self.assertEqual((values["MBX_GC_MAX_SIZE"], values["MBX_GC_MAX_TOTAL_SIZE"]), ("35GiB", "40GiB"))
            if scope.startswith("python"):
                self.assertEqual(calls, [f"mount --bind {base}/target target"])
                # The host and the container share the downloads and objects but not the toolchain.
                self.assertEqual({name: values[name] for name in ("CARGO_HOME", "MBX_CACHE_DIR", "RUSTUP_HOME")},
                                 {"CARGO_HOME": f"{base}/wheel/cargo", "MBX_CACHE_DIR": f"{base}/wheel/mbx",
                                  "RUSTUP_HOME": f"{base}/rustup"})
                continue
            self.assertNotIn("CARGO_HOME", values)
            if scope == "node-musl":
                self.assertEqual(calls, [f"mount --bind {base}/target target"])
            else:
                self.assertEqual(calls, [])

    def test_container_targets_resolve_under_the_mounted_checkout(self):
        # Maturin mounts GITHUB_WORKSPACE at its host path. Alpine uses /work.
        action = (ROOT / ".github/actions/linux-release/action.yml").read_text()
        self.assertIn('-v "$PWD:/work" -w /work', action)
        node = (ROOT / "scripts/node-native.sh").read_text()
        wheel = (WORKFLOWS / "python-wheels.yml").read_text().split("name: Build the wheel\n", 1)[1]
        for scope, workdir, command in (("node-musl", "/work", node),
                                        ("python-manylinux", "/workspace", wheel),
                                        ("python-musllinux", "/workspace", wheel)):
            values, calls = self.setup_volume(scope)
            target = re.search(r"--target-dir ([\w./-]+)", command).group(1)
            mounts = {Path(workdir, dest): src for _, _, src, dest in map(str.split, calls)}
            self.assertEqual(mounts[Path(workdir, target)], f"{values['SPARKLES_NVME']}/target")
            self.assertTrue(values["SPARKLES_NVME"].endswith(f"/sparkles-v2-{scope}"))

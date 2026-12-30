"""Check Nix production source exclusions and cache publishing policy."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import os
from pathlib import Path
import re
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[2]


class NixWorkflowTests(unittest.TestCase):
    def test_release_warmer_excludes_only_non_build_inputs(self):
        workflow = (ROOT / ".github/workflows/nix.yml").read_text()
        paths = workflow.split("    paths:", 1)[1].split("  workflow_dispatch:", 1)[0]
        for root, exclusions in {
            "crates": ["*/tests/**", "*/benches/**", "*/examples/**", "*/fuzz/**", "*/README.md"],
            "ui": ["README.md", "tests/**", "**/*.test.ts", "**/playwright.config.ts",
                   "**/playwright.*.config.ts", "src/lib/wasm/**"],
        }.items():
            included = paths.index(f"'{root}/**'")
            for pattern in exclusions:
                self.assertGreater(paths.index(f"'!{root}/{pattern}'"), included)
        self.assertNotIn("!crates/*/src/", paths)

    def test_nimbus_token_requires_exact_repository_and_ref(self):
        workflow = (ROOT / ".github/workflows/nix.yml").read_text()
        self.assertEqual(workflow.count("secrets.NIMBUS_AUTH_TOKEN"), 1)
        self.assertIn(
            "NIMBUS_AUTH_TOKEN: ${{ steps.trust.outputs.publish == 'true' && secrets.NIMBUS_AUTH_TOKEN || '' }}",
            workflow,
        )
        step = workflow.split("id: trust\n", 1)[1].split("\n      - ", 1)[0]
        command = textwrap.dedent(step.split("run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            for repo, ref, expected in [
                ("kclejeune/sparkles", "refs/heads/main", "true"),
                ("kclejeune/sparkles", "refs/heads/Main", "false"),
                ("kclejeune/sparkles", "refs/tags/main", "false"),
                ("kclejeune/sparkles", "refs/pull/1/merge", "false"),
                ("kclejeune/Sparkles", "refs/heads/main", "false"),
                ("fork/sparkles", "refs/heads/main", "false"),
            ]:
                with self.subTest(repo=repo, ref=ref):
                    output.write_text("")
                    env = dict(PATH=os.environ["PATH"], GITHUB_OUTPUT=str(output),
                               GITHUB_REPOSITORY=repo, GITHUB_REF=ref)
                    subprocess.run(["bash", "-eu", "-c", command], env=env, check=True)
                    self.assertEqual(output.read_text(), f"publish={expected}\n")


class NixSourceTests(unittest.TestCase):
    def test_core_exclusions_have_test_only_declarations(self):
        sources = (ROOT / "nix/sources.nix").read_text()
        entries = sources.split("coreTestModules = lib.fileset.unions [", 1)[1].split("];", 1)[0]
        paths = entries.split()
        self.assertTrue(paths)
        for entry in paths:
            with self.subTest(entry=entry):
                self.assertTrue(entry.startswith("../crates/sparkles-core/src/"))
                module = ROOT / "nix" / entry
                self.assertTrue(module.is_file())
                parent = module.parent
                declaration = parent / "mod.rs"
                if not declaration.exists():
                    declaration = parent.with_suffix(".rs")
                self.assertRegex(
                    declaration.read_text(),
                    rf"(?m)^#\[cfg\(test\)\]\nmod {re.escape(module.stem)};$",
                )

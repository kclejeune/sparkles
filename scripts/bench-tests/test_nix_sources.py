"""Keep the Nix production exclusions tied to standalone Rust test modules."""

from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]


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

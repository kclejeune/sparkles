"""Check which platforms contribute to each generated license document."""

import git_isolation  # noqa: F401, before importing any release scripts
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("licenses", ROOT / "scripts/third-party-licenses.py")
licenses = importlib.util.module_from_spec(spec)
spec.loader.exec_module(licenses)


class LicenseTargets(unittest.TestCase):
    def test_windows_arm64_is_enumerated_for_every_native_package(self):
        with (
            patch.object(licenses.sys, "argv", ["third-party-licenses.py", "--check"]),
            patch.object(licenses, "metadata", side_effect=lambda target, *args, **kwargs: target),
            patch.object(licenses, "linked", return_value=[]) as linked,
            patch.object(licenses, "render"),
            patch.object(licenses, "write_or_check"),
        ):
            licenses.main()
        packages = [call.args[1] for call in linked.call_args_list if call.args[0] == "aarch64-pc-windows-msvc"]
        self.assertCountEqual(packages, [
            "sparkles-server", "sparkles-py", "sparkles-ffi", "sparkles-node", "sparkles-desktop",
        ])

    def test_every_program_that_links_the_model_catalog_carries_its_license(self):
        # a document names its lock, and the lock says whether the program links the runtime
        locks = {}

        def render(pkgs, intro=None, lock="Cargo.lock", bundled=()):
            locks[lock.split(" and ")[0]] = licenses.MODEL_CATALOG in bundled

        with (
            patch.object(licenses.sys, "argv", ["third-party-licenses.py", "--check"]),
            patch.object(licenses, "metadata"),
            patch.object(licenses, "linked", return_value=[]),
            patch.object(licenses, "render", side_effect=render),
            patch.object(licenses, "write_or_check"),
        ):
            licenses.main()
        self.assertEqual(len(locks), 5)
        for lock, carried in locks.items():
            links = 'name = "sparkles-runtime"' in (ROOT / lock).read_text()
            self.assertEqual(carried, links, lock)

        text = (ROOT / licenses.MODEL_CATALOG[2]).read_text().strip()
        self.assertIn("Copyright (c) 2025 models.dev", text)
        self.assertIn(text, licenses.render([], bundled=[licenses.MODEL_CATALOG]))
        for name in ("THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES-DESKTOP.md"):
            self.assertIn(text, (ROOT / name).read_text(), name)

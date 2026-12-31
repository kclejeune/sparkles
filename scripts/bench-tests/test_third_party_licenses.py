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

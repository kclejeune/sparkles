"""Check scripts/check-main-guard.py, and that no tracked Python file has a statement below
its __main__ block, where a direct run would not reach it."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CHECK = ROOT / "scripts" / "check-main-guard.py"


class MainGuard(unittest.TestCase):
    def check(self, *args):
        return subprocess.run([sys.executable, str(CHECK), *map(str, args)], capture_output=True, text=True)

    def check_text(self, text):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "sample.py"
            path.write_text(text)
            return self.check(path)

    def test_every_tracked_file_ends_with_its_block(self):
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_a_statement_below_the_block_is_reported(self):
        for guard in ('if __name__ == "__main__":\n    main()\n', "if '__main__'==__name__:main()\n"):
            for below in ("class Later:\n    pass\n", "def later():\n    pass\n", "LATER = 1\n"):
                r = self.check_text("import sys\n" + guard + below)
                self.assertEqual(r.returncode, 1, guard + below)
                self.assertIn("sample.py:2: line ", r.stdout)

    def test_a_block_at_the_end_and_other_conditions_pass(self):
        for text in ("", "x = 1\n", 'x = 1\nif __name__ == "__main__":\n    x = 2\n# a comment\n',
                     'if __name__ != "__main__":\n    x = 1\ny = 2\n', "if True:\n    x = 1\ny = 2\n"):
            r = self.check_text(text)
            self.assertEqual((r.returncode, r.stdout), (0, ""), text)

    def test_a_file_that_does_not_parse_is_reported(self):
        self.assertEqual(self.check_text("def (:\n").returncode, 1)


if __name__ == "__main__":
    unittest.main()

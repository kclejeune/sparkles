"""Check the Windows storage archive and its filters."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ArchiveTest(unittest.TestCase):
    def test_windows_shards_share_one_archive_and_the_same_filter(self):
        workflow = (ROOT / ".github/workflows/windows-storage.yml").read_text()
        build, tests = workflow.split("\n  test-storage:\n")
        self.assertEqual(build.count("mbx nextest archive"), 1)
        self.assertNotIn("-E 'package", build)
        self.assertIn('shard: ["1/2", "2/2"]', tests)
        self.assertIn('--partition "count:$SHARD"', tests)
        self.assertIn("package(sparkles-backup) | (package(sparkles-core) & (test(~store::) | "
                      "test(~disk::))) | (package(sparkles) & test(~catalog::))", tests)
        self.assertEqual(workflow.count("name: windows-storage-tests"), 2)
        config = (ROOT / ".config/nextest.toml").read_text()
        windows = config.split("platform = 'cfg(windows)'")[1].split("priority = 100")[0]
        self.assertIn("a_partial_compaction_too_large_for_its_limit_falls_back_to_a_full_build", windows)
        self.assertIn("a21_random_histories_follow_the_three_way_rule", windows)

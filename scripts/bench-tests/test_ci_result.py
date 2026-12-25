import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ci_result", ROOT / "scripts/ci-result.py")
ci_result = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_result)


def needs(rust, build="success", checks="success"):
    outputs = {} if rust is None else {"rust": rust}
    return {"changes": {"result": "success", "outputs": outputs},
            "checks": {"result": checks, "outputs": {}},
            "build-core": {"result": build, "outputs": {}}}


class ResultTest(unittest.TestCase):
    def test_accepts_a_full_run_and_an_intended_skip(self):
        self.assertEqual(ci_result.problems(needs("true")), [])
        self.assertEqual(ci_result.problems(needs("false", build="skipped")), [])

    def test_rejects_every_other_result_of_a_required_job(self):
        for result in ("skipped", "failure", "cancelled"):
            self.assertEqual(ci_result.problems(needs("true", build=result)),
                             [f"build-core: {result} instead of success"])
            self.assertEqual(ci_result.problems(needs("false", build="skipped", checks=result)),
                             [f"checks: {result} instead of success"])

    def test_rejects_a_missing_filter_answer_when_everything_was_skipped(self):
        for rust in (None, ""):
            self.assertIn("changes: the rust output", ci_result.problems(needs(rust, build="skipped"))[0])


class WorkflowTest(unittest.TestCase):
    def test_the_result_job_needs_every_job_of_an_ordinary_run(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text()
        jobs = set(re.findall(r"^  ([a-z][a-z0-9-]*):$", text[text.index("\njobs:\n"):], re.M))
        block = text[text.index("\n  result:\n"):]
        listed = set(re.search(r"needs: \[([^\]]*)\]", block).group(1).split(", "))
        # Two run only by hand, and the pruner tests nothing.
        self.assertEqual(jobs - listed, {"result", "features", "other-platforms", "prune-caches"})


if __name__ == "__main__":
    unittest.main()

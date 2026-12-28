import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ci_result", ROOT / "scripts/ci-result.py")
ci_result = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_result)


def needs(selected, direct=False):
    outputs = {group: str(group in selected).lower() for group in ci_result.GROUPS}
    outputs["direct"] = str(direct).lower()
    states = {"changes": {"result": "success", "outputs": outputs}, "checks": {"result": "success"}}
    for group, jobs in ci_result.GROUPS.items():
        for job in jobs:
            run = group in selected and not (direct and job.startswith("test-"))
            states[job] = {"result": "success" if run else "skipped"}
    return states


class ResultTest(unittest.TestCase):
    def test_all_combinations_require_exact_results(self):
        from itertools import product

        for direct, *flags in product((True, False), repeat=len(ci_result.GROUPS) + 1):
            states = needs({g for g, enabled in zip(ci_result.GROUPS, flags) if enabled}, direct)
            self.assertEqual(ci_result.problems(states), [])
            for job, state in states.items():
                expected = state["result"]
                for actual in {"success", "skipped", "cancelled", "failure"} - {expected}:
                    state["result"] = actual
                    self.assertEqual(ci_result.problems(states), [f"{job}: {actual} instead of {expected}"])
                state["result"] = expected

    def test_rejects_missing_or_invalid_outputs_and_jobs(self):
        for group in (*ci_result.GROUPS, "direct"):
            for invalid in ("", "yes", None, False):
                states = needs(set())
                outputs = states["changes"]["outputs"]
                if invalid is None:
                    del outputs[group]
                else:
                    outputs[group] = invalid
                self.assertIn(f"changes: the {group} output", ci_result.problems(states)[0])
        states = needs(set())
        del states["test-timing"]
        self.assertIn("test-timing: missing", ci_result.problems(states)[0])
        self.assertIn("new-job: no result rule", ci_result.problems(dict(needs(set()), **{"new-job": {}})))


class WorkflowTest(unittest.TestCase):
    def test_the_result_job_needs_every_job_of_an_ordinary_run(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text()
        jobs = set(re.findall(r"^  ([a-z][a-z0-9-]*):$", text[text.index("\njobs:\n"):], re.M))
        block = text[text.index("\n  result:\n"):]
        listed = set(re.search(r"needs: \[([^\]]*)\]", block).group(1).split(", "))
        self.assertEqual(listed, set(ci_result.ALWAYS).union(*ci_result.GROUPS.values()))
        for group, members in ci_result.GROUPS.items():
            self.assertIn(f"{group}: ${{{{ steps.filter.outputs.{group} }}}}", text)
            for job in members:
                job_text = text.split(f"\n  {job}:\n", 1)[1].split("\n    steps:", 1)[0]
                if job == members[0]:
                    self.assertIn(f"if: needs.changes.outputs.{group} == 'true'", job_text)
                elif job.startswith("test-"):
                    self.assertIn(f"needs: [changes, {members[0]}]", job_text)
                    self.assertIn("if: needs.changes.outputs.direct == 'false'", job_text)
                else:
                    self.assertIn(f"needs: {members[0]}", job_text)
        # Two run only by hand, and the pruner tests nothing.
        self.assertEqual(jobs - listed, {"result", "features", "other-platforms", "prune-caches"})


if __name__ == "__main__":
    unittest.main()

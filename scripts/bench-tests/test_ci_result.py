import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("ci_result", ROOT / "scripts/ci-result.py")
ci_result = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_result)


def needs(selected):
    outputs = {group: str(group in selected).lower() for group in ci_result.GROUPS}
    states = {"changes": {"result": "success", "outputs": outputs}, "checks": {"result": "success"}}
    states["release-tag"] = {"result": "skipped"}
    states["rust"] = {"result": "success" if selected & set(ci_result.RUST_GROUPS) else "skipped"}
    states["clippy"] = {"result": "success" if "clippy" in selected else "skipped"}
    return states


class ResultTest(unittest.TestCase):
    def test_all_combinations_require_exact_results(self):
        from itertools import product

        for flags in product((True, False), repeat=len(ci_result.GROUPS)):
            states = needs({g for g, enabled in zip(ci_result.GROUPS, flags) if enabled})
            self.assertEqual(ci_result.problems(states), [])
            for job, state in states.items():
                expected = state["result"]
                for actual in {"success", "skipped", "cancelled", "failure"} - {expected}:
                    state["result"] = actual
                    self.assertEqual(ci_result.problems(states), [f"{job}: {actual} instead of {expected}"])
                state["result"] = expected

    def test_main_push_requires_a_completed_tag_lookup(self):
        states = needs(set())
        self.assertEqual(ci_result.problems(states, main_push=True), ["release-tag: skipped instead of success"])
        states["release-tag"]["result"] = "success"
        self.assertEqual(ci_result.problems(states, main_push=True), [])

    def test_rejects_missing_or_invalid_outputs_and_jobs(self):
        for group in ci_result.GROUPS:
            for invalid in ("", "yes", None, False):
                states = needs(set())
                outputs = states["changes"]["outputs"]
                if invalid is None:
                    del outputs[group]
                else:
                    outputs[group] = invalid
                self.assertIn(f"changes: the {group} output", ci_result.problems(states)[0])
        for job in ("rust", "clippy"):
            states = needs(set())
            del states[job]
            self.assertIn(f"{job}: missing", ci_result.problems(states)[0])
        self.assertIn("new-job: no result rule", ci_result.problems(dict(needs(set()), **{"new-job": {}})))


class WorkflowTest(unittest.TestCase):
    def test_the_result_job_needs_every_job_of_an_ordinary_run(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text()
        jobs = set(re.findall(r"^  ([a-z][a-z0-9-]*):$", text[text.index("\njobs:\n"):], re.M))
        block = text[text.index("\n  result:\n"):]
        listed = set(re.search(r"needs: \[([^\]]*)\]", block).group(1).split(", "))
        self.assertEqual(listed, {*ci_result.ALWAYS, "release-tag", "rust", "clippy"})
        rust = text.split("\n  rust:\n")[1].split("\n    steps:", 1)[0]
        condition = " || ".join(f"needs.changes.outputs.{g} == 'true'" for g in ci_result.RUST_GROUPS)
        self.assertIn(f"if: {condition}\n", rust)
        for group in ci_result.GROUPS:
            self.assertIn(f"{group}: ${{{{ steps.filter.outputs.{group} }}}}", text)
        for group in ci_result.RUST_GROUPS:
            self.assertIn(f"{group.upper()}: ${{{{ needs.changes.outputs.{group} }}}}", rust)
        self.assertIn('CLIPPY: "false"', rust)
        clippy = text.split("\n  clippy:\n")[1].split("\n    steps:", 1)[0]
        self.assertIn("if: needs.changes.outputs.clippy == 'true'\n", clippy)
        self.assertIn('TESTS: "false"', clippy)
        self.assertIn('DOCTESTS: "false"', clippy)
        self.assertIn('CLIPPY: "true"', clippy)
        # Two run only by hand, and the pruner tests nothing.
        self.assertEqual(jobs - listed, {"result", "features", "other-platforms", "prune-caches"})


if __name__ == "__main__":
    unittest.main()

"""Run with python3 -m unittest discover -s scripts/ql-compare."""

import contextlib
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import run


def result(header, rows):
    return run.canonical({"head": {"vars": header}, "results": {"bindings": rows}})


class AnswerTests(unittest.TestCase):
    def test_set_and_projection(self):
        x = {"x": {"type": "uri", "value": "urn:x"}}
        y = {"y": {"type": "literal", "value": ""}}
        self.assertEqual(result(["x", "y"], [x, y, x]), result(["y", "x"], [y, x]))
        self.assertNotEqual(result(["x"], []), result(["y"], []))
        self.assertNotEqual(result(["y"], [y]), result(["y"], [{}]))
        with self.assertRaises(ValueError):
            result(["y"], [x])

    def test_term_identity(self):
        literal = {"type": "literal", "value": "1"}
        self.assertEqual(
            run.term(literal), run.term(dict(literal, datatype=run.XSD + "string"))
        )
        self.assertNotEqual(
            run.term(literal), run.term(dict(literal, datatype=run.XSD + "integer"))
        )
        self.assertNotEqual(run.term(literal), run.term(dict(literal, type="uri")))
        self.assertEqual(
            run.term({**literal, "xml:lang": "fr"}),
            run.term({**literal, "xml:lang": "FR"}),
        )
        with self.assertRaises(ValueError):
            run.term(dict(literal, type="bnode"))

    def test_npd_only_rewrites_queries(self):
        args = SimpleNamespace(suite="npd", sparkles="sparkles", rl=False)
        with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
            with patch("run.npd"), patch("run.setup"):
                Path("asserted.nt").write_text("<urn:s> <urn:p> <urn:o> .")
                run.prepare(args)
            jdbc = Path("export.properties").read_text()
            self.assertIn("MODE=PostgreSQL", jdbc)
            self.assertNotIn("existentialReasoning", jdbc)
            self.assertEqual(
                Path("db.properties").read_text(),
                jdbc + "ontop.existentialReasoning=true\n",
            )

    def test_timeout_and_failed_output_cannot_compare_as_empty(self):
        with tempfile.TemporaryDirectory() as tmp, patch("run.subprocess.run") as call:
            name = str(Path(tmp) / "trial")
            call.side_effect = subprocess.TimeoutExpired("query", 60)
            info, rows = run.execute(name, ["query"], name + ".stdout")
            self.assertEqual(call.call_args.kwargs["timeout"], 60)
            self.assertEqual(info["status"], "timeout")
            self.assertIsNone(rows)
            call.side_effect = None
            for rc, status in [(1, "failed"), (0, "invalid")]:
                call.return_value = subprocess.CompletedProcess(["query"], rc)
                info, rows = run.execute(name, ["query"], name + ".stdout")
                self.assertEqual(info["status"], status)
                self.assertIsNone(rows)


if __name__ == "__main__":
    unittest.main()

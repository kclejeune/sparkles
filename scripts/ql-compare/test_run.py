"""Run with python3 -m unittest discover -s scripts/ql-compare."""

import contextlib
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import run


def payload(header, rows):
    return {"head": {"vars": header}, "results": {"bindings": rows}}


def result(header, rows):
    return run.canonical(payload(header, rows))


class AnswerTests(unittest.TestCase):
    def test_bag_and_projection(self):
        x = {"x": {"type": "uri", "value": "urn:x"}}
        y = {"y": {"type": "literal", "value": ""}}
        self.assertEqual(
            result(["x", "y"], [x, y, x]), result(["y", "x"], [y, x, x])
        )
        self.assertNotEqual(result(["x", "y"], [x, y, x]), result(["y", "x"], [y, x]))
        self.assertNotEqual(result(["x"], []), result(["y"], []))
        self.assertNotEqual(result(["y"], [y]), result(["y"], [{}]))
        with self.assertRaises(ValueError):
            result(["y"], [x])

    def test_multiplicity_mismatch_and_digest(self):
        a = {"x": {"type": "uri", "value": "urn:a"}}
        b = {"x": {"type": "uri", "value": "urn:b"}}
        h1, bag1 = result(["x"], [a, a, b])
        h2, bag2 = result(["x"], [a, b])
        h3, bag3 = result(["x"], [a, b, b])

        self.assertNotEqual(run.bag_digest(h1, bag1), run.bag_digest(h2, bag2))
        self.assertNotEqual(run.bag_digest(h1, bag1), run.bag_digest(h3, bag3))

        dropped = run.compare_answers(h1, (bag1, None), h2, (bag2, None))
        self.assertFalse(dropped["agree"])
        self.assertEqual(dropped["missing"], 1)
        self.assertEqual(dropped["extra"], 0)

        # Equal total row count (3 vs 3) and equal distinct set ({a, b}), different multiplicities.
        shifted = run.compare_answers(h1, (bag1, None), h3, (bag3, None))
        self.assertFalse(shifted["agree"])
        self.assertEqual(shifted["missing"], 1)
        self.assertEqual(shifted["extra"], 1)

    def test_order_by_checked_with_ties_allowed(self):
        query = "SELECT ?k ?v WHERE { ?k <urn:p> ?v } ORDER BY ?k"
        r1 = {"k": {"type": "uri", "value": "urn:a"}, "v": {"type": "uri", "value": "urn:1"}}
        r2 = {"k": {"type": "uri", "value": "urn:a"}, "v": {"type": "uri", "value": "urn:2"}}
        r3 = {"k": {"type": "uri", "value": "urn:b"}, "v": {"type": "uri", "value": "urn:3"}}

        ref_doc = payload(["k", "v"], [r1, r2, r3])
        tied_doc = payload(["k", "v"], [r2, r1, r3])
        wrong_doc = payload(["k", "v"], [r3, r1, r2])

        ref_h, ref_bag = run.canonical(ref_doc)
        tied_h, tied_bag = run.canonical(tied_doc)
        wrong_h, wrong_bag = run.canonical(wrong_doc)

        ref_ord = run.order_sequence(query, ref_doc)
        tied_ord = run.order_sequence(query, tied_doc)
        wrong_ord = run.order_sequence(query, wrong_doc)

        self.assertIsNotNone(ref_ord)
        tied_cmp = run.compare_answers(ref_h, (ref_bag, ref_ord), tied_h, (tied_bag, tied_ord))
        self.assertTrue(tied_cmp["agree"])
        self.assertTrue(tied_cmp["same_order"])

        wrong_cmp = run.compare_answers(
            ref_h, (ref_bag, ref_ord), wrong_h, (wrong_bag, wrong_ord)
        )
        self.assertFalse(wrong_cmp["agree"])
        self.assertFalse(wrong_cmp["same_order"])
        self.assertEqual(wrong_cmp["missing"], 0)
        self.assertEqual(wrong_cmp["extra"], 0)

    def test_smoke_csv_requires_exact_header_and_single_row(self):
        with tempfile.TemporaryDirectory() as tmp:
            csv_path = Path(tmp) / "cli.csv"
            csv_path.write_text("x\r\nurn:example:ada\r\n")
            run.verify_smoke_csv(csv_path)

            for bad in [
                "y\nurn:example:ada\n",
                "x\nurn:example:ada\nurn:example:extra\n",
                "x\nurn:example:ada_suffix\n",
                "urn:example:ada\n",
            ]:
                csv_path.write_text(bad)
                with self.assertRaises(ValueError):
                    run.verify_smoke_csv(csv_path)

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
            with patch("run.npd"), patch("run.setup") as mock_setup:
                Path("asserted.nt").write_text("<urn:s> <urn:p> <urn:o> .")
                run.prepare(args)
            mock_setup.assert_called_once_with(
                "sparkles",
                "load",
                "--create",
                "--loc",
                "ql.db",
                "asserted.nt",
                "schema.owl",
            )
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

"""Independent SP2Bench oracle regressions for DISTINCT pairs and earliest-author years."""

import importlib.util
import pathlib
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "bench-sp2b/oracle.py"
SPEC = importlib.util.spec_from_file_location("sp2b_oracle", SCRIPT)
oracle = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(oracle)


class SP2BOracleTests(unittest.TestCase):
    def tables(self, triples):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / "source.nt"
            path.write_text("\n".join(f"{s} {p} {o} ." for s, p, o in triples) + "\n")
            return oracle.source_tables(path)

    def test_q4_distinct_names_across_shared_journals(self):
        triples = [(doc, oracle.RDF_TYPE, oracle.ARTICLE) for doc in ("<urn:a>", "<urn:b>", "<urn:c>")]
        triples += [("<urn:a>", oracle.CREATOR, "_:alice"), ("<urn:b>", oracle.CREATOR, "_:bob"),
                    ("<urn:c>", oracle.CREATOR, "_:another-alice"),
                    ("_:alice", oracle.NAME, '"Alice"'), ("_:bob", oracle.NAME, '"Bob"'),
                    ("_:another-alice", oracle.NAME, '"Alice"')]
        triples += [(doc, oracle.JOURNAL, journal) for doc in ("<urn:a>", "<urn:b>", "<urn:c>") for journal in ("<urn:j1>", "<urn:j2>")]
        tables, names, _ = self.tables(triples + triples[:2])
        self.assertEqual(list(oracle.q4_rows(tables, names)), [
            (("lit", "Alice", oracle.XSD + "string"), ("lit", "Bob", oracle.XSD + "string"))])

    def test_q6_checks_all_author_years_and_preserves_outer_join_multiplicity(self):
        integer = lambda year: f'"{year}"^^<{oracle.XSD}integer>'
        triples = [("<urn:class1>", oracle.SUBCLASS, oracle.DOCUMENT), ("<urn:class2>", oracle.SUBCLASS, oracle.DOCUMENT),
                   ("<urn:old>", oracle.RDF_TYPE, "<urn:class1>"), ("<urn:new>", oracle.RDF_TYPE, "<urn:class1>"),
                   ("<urn:new>", oracle.RDF_TYPE, "<urn:class2>"),
                   ("<urn:old>", oracle.ISSUED, integer(1999)), ("<urn:new>", oracle.ISSUED, integer(2000)),
                   ("<urn:old>", oracle.CREATOR, "_:alice"), ("<urn:new>", oracle.CREATOR, "_:alice"),
                   ("<urn:new>", oracle.CREATOR, "_:bob"), ("<urn:new>", oracle.CREATOR, "_:bob2"),
                   ("_:alice", oracle.NAME, '"Alice"'), ("_:bob", oracle.NAME, '"Bob"'), ("_:bob2", oracle.NAME, '"Bob"')]
        tables, names, years = self.tables(triples)
        rows = list(oracle.q6_rows(tables, names, years))
        self.assertEqual(len(rows), 5)
        self.assertEqual(sum(row[1][1] == "Alice" for row in rows), 1)
        self.assertEqual(sum(row[1][1] == "Bob" for row in rows), 4)
        self.assertTrue(all(row[0] == ("uri", "urn:new") for row in rows if row[1][1] == "Bob"))

    def test_source_assumptions_fail_explicitly(self):
        with self.assertRaisesRegex(ValueError, "xsd:string"):
            self.tables([("_:a", oracle.NAME, '"Name"@en')])
        with self.assertRaisesRegex(ValueError, "xsd:integer"):
            self.tables([("<urn:a>", oracle.ISSUED, '"2000"')])

    def test_q5a_q8_and_q12b_reconstruct_answers_and_emit_bound_validation(self):
        import hashlib
        import json
        import subprocess
        import sys
        triples = [
            ("<urn:art1>", oracle.RDF_TYPE, oracle.ARTICLE),
            ("<urn:art1>", oracle.CREATOR, "_:p1"),
            ("<urn:art2>", oracle.RDF_TYPE, oracle.ARTICLE),
            ("<urn:art2>", oracle.CREATOR, "_:p3"),
            ("<urn:inp1>", oracle.RDF_TYPE, "<http://localhost/vocabulary/bench/Inproceedings>"),
            ("<urn:inp1>", oracle.CREATOR, "_:p2"),
            ("_:p1", oracle.NAME, '"Alice"'),
            ("_:p2", oracle.NAME, '"Alice"'),
            ("_:p3", oracle.NAME, '"Solo"'),
            # Paul Erdoes coauthor graph (distance 1 = Bob, distance 2 = Carol)
            ("<urn:erdoes>", oracle.RDF_TYPE, "<http://xmlns.com/foaf/0.1/Person>"),
            ("<urn:erdoes>", oracle.NAME, '"Paul Erdoes"'),
            ("<urn:bob>", oracle.NAME, '"Bob"'),
            ("<urn:carol>", oracle.NAME, '"Carol"'),
            ("<urn:d1>", oracle.CREATOR, "<urn:erdoes>"),
            ("<urn:d1>", oracle.CREATOR, "<urn:bob>"),
            ("<urn:d2>", oracle.CREATOR, "<urn:bob>"),
            ("<urn:d2>", oracle.CREATOR, "<urn:carol>"),
        ]
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            source = root / "data.nt"
            source.write_text("\n".join(f"{s} {p} {o} ." for s, p, o in triples) + "\n")
            qdir = root / "queries"
            qdir.mkdir()
            for q in ("q5a", "q8", "q12b"):
                (qdir / f"{q}.rq").write_text(f"# {q}\n")
            # Run standalone oracle first to get exact hashes
            oracle_out = root / "oracle.json"
            proc = subprocess.run([sys.executable, str(SCRIPT), str(source), str(qdir), str(oracle_out)],
                                  capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            ora = json.loads(oracle_out.read_text())
            self.assertEqual(ora["queries"]["q5a"]["rows"], 1)
            self.assertEqual(ora["queries"]["q8"]["rows"], 2)
            self.assertEqual(ora["queries"]["q12b"]["rows"], 1)
            self.assertTrue(ora["queries"]["q12b"]["boolean"])
            # Now run validation mode against answers.json with one matching engine, one wrong engine, and one error engine
            answers = {
                "q5a": {
                    "sparkles": {**ora["queries"]["q5a"]},
                    "qlever": {"rows": "error", "error": "timeout", "failure_class": "timeout",
                               "query_sha256": ora["queries"]["q5a"]["query_sha256"]},
                },
                "q8": {
                    "sparkles": {**ora["queries"]["q8"]},
                    "qlever": {"rows": 0, "exact": "0" * 16, "value": "0" * 16,
                               "query_sha256": ora["queries"]["q8"]["query_sha256"]},
                },
                "q12b": {
                    "sparkles": {**ora["queries"]["q12b"]},
                    "qlever": {"rows": 1, "exact": hashlib.sha256(repr((False,)).encode()).hexdigest()[:16],
                               "value": hashlib.sha256(repr((False,)).encode()).hexdigest()[:16],
                               "query_sha256": ora["queries"]["q12b"]["query_sha256"]},
                },
            }
            ans_path = root / "answers.json"
            ans_path.write_text(json.dumps(answers))
            val_out = root / "answer-validation.json"
            proc = subprocess.run(
                [sys.executable, str(SCRIPT), str(source), str(qdir), str(oracle_out),
                 "--answers", str(ans_path), "--validation-out", str(val_out),
                 "--names", "q5a", "q8", "q12b", "--engines", "sparkles", "qlever"],
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            val = json.loads(val_out.read_text())
            self.assertEqual(val["version"], 1)
            self.assertEqual(val["queries"]["q5a"]["sparkles"]["status"], "ok")
            self.assertEqual(val["queries"]["q5a"]["qlever"]["status"], "capture-error")
            self.assertEqual(val["queries"]["q8"]["sparkles"]["status"], "ok")
            self.assertEqual(val["queries"]["q8"]["qlever"]["status"], "disagrees")
            self.assertTrue(val["queries"]["q8"]["qlever"]["problems"])
            self.assertEqual(val["queries"]["q12b"]["sparkles"]["status"], "ok")
            self.assertEqual(val["queries"]["q12b"]["qlever"]["status"], "disagrees")
            # Confirm bench-record.py admits sparkles as ok and marks qlever as wrong-answer
            rec_spec = importlib.util.spec_from_file_location("bench_record", SCRIPT.parents[1] / "bench-record.py")
            rec_mod = importlib.util.module_from_spec(rec_spec)
            rec_spec.loader.exec_module(rec_mod)
            fps = rec_mod.fingerprints(answers, val, [val["source_sha256"]])
            self.assertTrue(fps["q5a", "sparkles"]["agrees"])
            self.assertEqual(rec_mod.status_of([0], [.01], fps["q8", "qlever"]), "wrong-answer")
            self.assertEqual(rec_mod.status_of([0], [.01], fps["q12b", "qlever"]), "wrong-answer")
            self.assertEqual(rec_mod.status_of([0], [.01], fps["q8", "sparkles"]), "ok")

    def test_algorithm_mismatch_is_isolated_as_capture_error(self):
        expected = {"q4": {"rows": 1, "exact": "row-sha256-v1:" + "a" * 64,
                           "value": "row-sha256-v1:" + "a" * 64, "query_sha256": "q4sha"}}
        answers = {"q4": {"sparkles": {"rows": 1, "exact": "1234567890abcdef",
                                       "value": "1234567890abcdef", "query_sha256": "q4sha"}}}
        val = oracle.build_validation("src", expected, answers)
        self.assertEqual(val["queries"]["q4"]["sparkles"]["status"], "capture-error")

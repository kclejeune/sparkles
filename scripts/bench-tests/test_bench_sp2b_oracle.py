"""Independent SP2Bench oracle regressions for DISTINCT pairs and earliest-author years."""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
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
            retained_qdir = pathlib.Path(__file__).resolve().parents[2] / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries"
            for q in ("q5a", "q8", "q12b"):
                (qdir / f"{q}.rq").write_bytes((retained_qdir / f"{q}.rq").read_bytes())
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

    def test_algorithm_mismatch_is_isolated_through_recorder_and_summary_and_rejects_stale(self):
        import json
        import subprocess
        import sys
        retained_qdir = pathlib.Path(__file__).resolve().parents[2] / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries"
        triples = [
            ("<urn:a>", oracle.RDF_TYPE, oracle.ARTICLE),
            ("<urn:b>", oracle.RDF_TYPE, oracle.ARTICLE),
            ("<urn:a>", oracle.CREATOR, "_:alice"),
            ("<urn:b>", oracle.CREATOR, "_:bob"),
            ("_:alice", oracle.NAME, '"Alice"'),
            ("_:bob", oracle.NAME, '"Bob"'),
            ("<urn:a>", oracle.JOURNAL, "<urn:j1>"),
            ("<urn:b>", oracle.JOURNAL, "<urn:j1>"),
        ]
        for mode in ("mixed", "all-mismatched"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as d:
                root = pathlib.Path(d)
                source = root / "data.nt"
                source.write_text("\n".join(f"{s} {p} {o} ." for s, p, o in triples) + "\n")
                qdir = root / "queries"
                qdir.mkdir()
                (qdir / "q4.rq").write_bytes((retained_qdir / "q4.rq").read_bytes())
                res = root / "results"
                res.mkdir()
                ora_out = res / "sp2b-oracle.json"
                proc = subprocess.run([sys.executable, str(SCRIPT), str(source), str(qdir), str(ora_out)],
                                      capture_output=True, text=True)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                ora = json.loads(ora_out.read_text())
                q4_exp = ora["queries"]["q4"]
                mismatched = {"rows": 1, "exact": "1234567890abcdef", "value": "1234567890abcdef",
                              "query_sha256": q4_exp["query_sha256"]}
                if mode == "mixed":
                    answers = {"q4": {"sparkles": dict(q4_exp), "fluree": mismatched}}
                    timings = [{"command": "sparkles", "mean": 0.01, "stddev": 0, "times": [0.01], "exit_codes": [0]},
                               {"command": "fluree", "mean": 0.02, "stddev": 0, "times": [0.02], "exit_codes": [0]}]
                else:
                    answers = {"q4": {"fluree": mismatched}}
                    timings = [{"command": "fluree", "mean": 0.02, "stddev": 0, "times": [0.02], "exit_codes": [0]}]
                (res / "answers.json").write_text(json.dumps(answers))
                (res / "q4.json").write_text(json.dumps({"results": timings}))
                (res / "manifest.json").write_text(json.dumps({"data": {"sp2b": {"sha256": ora["source_sha256"]}}}))
                val_out = res / "answer-validation.json"
                proc = subprocess.run(
                    [sys.executable, str(SCRIPT), str(source), str(qdir), str(ora_out),
                     "--answers", str(res / "answers.json"), "--validation-out", str(val_out),
                     "--names", "q4"],
                    capture_output=True, text=True,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                val = json.loads(val_out.read_text())
                self.assertEqual(val["queries"]["q4"]["fluree"]["status"], "algorithm-mismatch")

                rec_out = res / "record.json"
                rec_cmd = [sys.executable, str(SCRIPT.parents[1] / "bench-record.py"), "build",
                           "--suite", "sp2bench", "--scale", "tiny", "--results", str(res),
                           "--manifest", str(res / "manifest.json"), "--out", str(rec_out), "--queries", "q4"]
                rec_run = subprocess.run(rec_cmd, capture_output=True, text=True)
                self.assertEqual(rec_run.returncode, 0, rec_run.stderr)
                rec = json.loads(rec_out.read_text())
                by_eng = {r["engine"]: r for r in rec["results"]}
                self.assertEqual(by_eng["fluree"]["status"], "error")
                self.assertEqual(by_eng["fluree"]["failure_class"], "fingerprint-algorithm-mismatch")
                self.assertIsNone(by_eng["fluree"]["answer"])
                if mode == "mixed":
                    self.assertEqual(by_eng["sparkles"]["status"], "ok")
                    self.assertTrue(by_eng["sparkles"]["answer"]["agrees"])

                sum_run = subprocess.run([sys.executable, str(SCRIPT.parents[1] / "bench-summary.py"), str(res), "q4"],
                                         capture_output=True, text=True)
                self.assertEqual(sum_run.returncode, 0, sum_run.stderr)
                summary = (res / "summary.md").read_text()
                self.assertIn("fingerprint algorithm", summary)
                if mode == "mixed":
                    self.assertIn("**10.0 ± 0.0**", summary)

                # Mutating the captured answer after validation must trip stale-receipt refusal.
                answers["q4"]["fluree"]["value"] = "fedcba0987654321"
                (res / "answers.json").write_text(json.dumps(answers))
                stale_rec = subprocess.run(rec_cmd, capture_output=True, text=True)
                self.assertNotEqual(stale_rec.returncode, 0)
                self.assertIn("stale or invalid", stale_rec.stderr)
                stale_sum = subprocess.run([sys.executable, str(SCRIPT.parents[1] / "bench-summary.py"), str(res), "q4"],
                                           capture_output=True, text=True)
                self.assertNotEqual(stale_sum.returncode, 0)
                self.assertIn("stale or invalid", stale_sum.stderr)

    def test_stale_algorithm_mismatch_receipt_does_not_overwrite_failed_recapture_diagnostics(self):
        import json
        import subprocess
        import sys
        with tempfile.TemporaryDirectory() as d:
            res = pathlib.Path(d)
            (res / "manifest.json").write_text(json.dumps({"data": {"sp2b": {"sha256": "new-source"}}}))
            (res / "answers.json").write_text(json.dumps({
                "q4": {
                    "fluree": {"rows": "error", "error": "no complete answer in 600 s",
                               "failure_class": "timeout", "query_sha256": "new-query"},
                }
            }))
            (res / "q4.json").write_text(json.dumps({
                "results": [{"command": "fluree", "mean": 600.0, "stddev": 0, "times": [600.0], "exit_codes": [28]}]
            }))
            (res / "answer-validation.json").write_text(json.dumps({
                "version": 1,
                "source_sha256": "old-source",
                "queries": {
                    "q4": {
                        "fluree": {
                            "status": "algorithm-mismatch",
                            "problems": ["fingerprint algorithm canonical-sha256-v1 differs from source oracle row-sha256-v1"],
                            "policy": "sp2bench-source-triple-reconstruction-v1",
                            "query_sha256": "old-query",
                            "fingerprint": {"rows": 1, "exact": "1234567890abcdef", "value": "1234567890abcdef"},
                        }
                    }
                },
            }))
            rec_out = res / "record.json"
            proc = subprocess.run(
                [sys.executable, str(SCRIPT.parents[1] / "bench-record.py"), "build",
                 "--suite", "sp2bench", "--scale", "tiny", "--results", str(res),
                 "--manifest", str(res / "manifest.json"), "--out", str(rec_out),
                 "--max-time", "600", "--queries", "q4"],
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            row = json.loads(rec_out.read_text())["results"][0]
            self.assertEqual(row["status"], "timeout")
            self.assertEqual(row["failure_class"], "timeout")
            self.assertEqual(row["status_reasons"], ["no complete answer in 600 s"])

    def test_modified_sp2b_query_bytes_are_refused(self):
        import subprocess
        import sys
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            source = root / "data.nt"
            source.write_text("")
            qdir = root / "queries"
            qdir.mkdir()
            (qdir / "q4.rq").write_text("# tampered query\n")
            proc = subprocess.run([sys.executable, str(SCRIPT), str(source), str(qdir), str(root / "ora.json")],
                                  capture_output=True, text=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("unsupported SP2Bench q4 query", proc.stderr)

    def test_invalid_ask_string_boolean_cannot_be_certified_end_to_end(self):
        import http.server
        import json
        import subprocess
        import sys
        import threading

        class BadAskHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                self.rfile.read(n)
                body = b'{"head": {}, "boolean": "false"}'
                self.send_response(200)
                self.send_header("Content-Type", "application/sparql-results+json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), BadAskHandler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        retained_qdir = pathlib.Path(__file__).resolve().parents[2] / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries"
        triples = [
            ("<urn:erdoes>", oracle.RDF_TYPE, "<http://xmlns.com/foaf/0.1/Person>"),
            ("<urn:erdoes>", oracle.NAME, '"Paul Erdoes"'),
            ("<urn:bob>", oracle.NAME, '"Bob"'),
            ("<urn:d1>", oracle.CREATOR, "<urn:erdoes>"),
            ("<urn:d1>", oracle.CREATOR, "<urn:bob>"),
        ]
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            source = root / "data.nt"
            source.write_text("\n".join(f"{s} {p} {o} ." for s, p, o in triples) + "\n")
            qdir = root / "queries"
            qdir.mkdir()
            q12b = qdir / "q12b.rq"
            q12b.write_bytes((retained_qdir / "q12b.rq").read_bytes())
            res = root / "results"
            res.mkdir()
            ans = res / "answers.json"
            port = server.server_address[1]
            subprocess.run(
                [sys.executable, str(SCRIPT.parents[1] / "bench-answers.py"),
                 f"127.0.0.1:{port}/sparql", str(q12b), str(ans), "q12b", "broken"],
                check=True, capture_output=True, text=True,
            )
            captured = json.loads(ans.read_text())["q12b"]["broken"]
            self.assertEqual(captured["rows"], "error")
            self.assertEqual(captured["failure_class"], "invalid-response")
            ora_out = res / "sp2b-oracle.json"
            val_out = res / "answer-validation.json"
            proc = subprocess.run(
                [sys.executable, str(SCRIPT), str(source), str(qdir), str(ora_out),
                 "--answers", str(ans), "--validation-out", str(val_out), "--names", "q12b"],
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            val = json.loads(val_out.read_text())
            self.assertEqual(val["queries"]["q12b"]["broken"]["status"], "capture-error")
            (res / "manifest.json").write_text(json.dumps({"data": {"sp2b": {"sha256": val["source_sha256"]}}}))
            rec_out = res / "record.json"
            rec_proc = subprocess.run(
                [sys.executable, str(SCRIPT.parents[1] / "bench-record.py"), "build",
                 "--suite", "sp2bench", "--scale", "tiny", "--results", str(res),
                 "--manifest", str(res / "manifest.json"), "--out", str(rec_out), "--queries", "q12b"],
                capture_output=True, text=True,
            )
            self.assertEqual(rec_proc.returncode, 0, rec_proc.stderr)
            row = json.loads(rec_out.read_text())["results"][0]
            self.assertEqual(row["status"], "error")
            self.assertEqual(row["failure_class"], "invalid-response")
            self.assertIsNone(row["answer"])

    def test_oracle_skips_at_or_above_max_triples_and_bench_sp2b_streams_q2(self):
        import json
        import subprocess
        import sys

        sp2b_sh = (SCRIPT.parents[1] / "bench-sp2b.sh").read_text()
        self.assertIn("ANSWERS_TSV_QUERIES=${ANSWERS_TSV_QUERIES-q2 q4 q6}", sp2b_sh)

        retained_qdir = pathlib.Path(__file__).resolve().parents[2] / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries"
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            source = root / "data.nt"
            source.write_text("<urn:a> <urn:p> <urn:b> .\n" * 5)
            qdir = root / "queries"
            qdir.mkdir()
            (qdir / "q4.rq").write_bytes((retained_qdir / "q4.rq").read_bytes())
            ora_out = root / "sp2b-oracle.json"
            val_out = root / "answer-validation.json"

            # Guard via --triples hint (100M default limit)
            proc = subprocess.run(
                [sys.executable, str(SCRIPT), str(source), str(qdir), str(ora_out),
                 "--validation-out", str(val_out), "--triples", "100000000"],
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("skipping source-triple reconstruction", proc.stderr)
            ora = json.loads(ora_out.read_text())
            val = json.loads(val_out.read_text())
            self.assertTrue(ora["skipped"])
            self.assertEqual(ora["queries"], {})
            self.assertEqual(val["version"], 1)
            self.assertTrue(val["skipped"])
            self.assertEqual(val["queries"], {})

            # Guard via line count when --triples hint is omitted
            ora_out.unlink()
            val_out.unlink()
            proc2 = subprocess.run(
                [sys.executable, str(SCRIPT), str(source), str(qdir), str(ora_out),
                 "--validation-out", str(val_out), "--max-triples", "5"],
                capture_output=True, text=True,
            )
            self.assertEqual(proc2.returncode, 0, proc2.stderr)
            self.assertTrue(json.loads(ora_out.read_text())["skipped"])
            self.assertTrue(json.loads(val_out.read_text())["skipped"])

    def test_q2_ordered_streamed_tsv_matches_json_order_digest_and_detects_misorder(self):
        import http.server
        import json
        import subprocess
        import sys
        import threading

        xsd_int = "http://www.w3.org/2001/XMLSchema#integer"
        # Two rows tied on ?yr (1998) followed by 2001, plus an unbound ?abstract on one row.
        rows_ordered = [
            {"inproc": {"type": "uri", "value": "urn:p1"}, "yr": {"type": "literal", "value": "1998", "datatype": xsd_int},
             "abstract": {"type": "literal", "value": "First"}},
            {"inproc": {"type": "uri", "value": "urn:p2"}, "yr": {"type": "literal", "value": "1998", "datatype": xsd_int}},
            {"inproc": {"type": "uri", "value": "urn:p3"}, "yr": {"type": "literal", "value": "2001", "datatype": xsd_int},
             "abstract": {"type": "literal", "value": "Later"}},
        ]
        # Same rows with the two tied 1998 rows swapped (valid ORDER BY ?yr tie-break)
        rows_tie_swapped = [rows_ordered[1], rows_ordered[0], rows_ordered[2]]
        # Wrong order (2001 before 1998)
        rows_wrong_order = [rows_ordered[2], rows_ordered[0], rows_ordered[1]]

        def to_tsv(rows):
            lines = ["?inproc\t?yr\t?abstract"]
            for r in rows:
                inproc = f"<{r['inproc']['value']}>"
                yr = r["yr"]["value"]  # TSV integer shorthand
                ab = f'"{r["abstract"]["value"]}"' if "abstract" in r else ""
                lines.append(f"{inproc}\t{yr}\t{ab}")
            return ("\n".join(lines) + "\n").encode("utf-8")

        def to_json(rows):
            return json.dumps({
                "head": {"vars": ["inproc", "yr", "abstract"]},
                "results": {"bindings": rows},
            }).encode("utf-8")

        routes = {
            "/ordered": rows_ordered,
            "/tie-swapped": rows_tie_swapped,
            "/wrong-order": rows_wrong_order,
        }

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                self.rfile.read(n)
                rows = routes[self.path]
                accept = self.headers.get("Accept", "")
                if "tab-separated-values" in accept:
                    body = to_tsv(rows)
                    ctype = "text/tab-separated-values"
                else:
                    body = to_json(rows)
                    ctype = "application/sparql-results+json"
                self.send_response(200)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        retained_q2 = (
            pathlib.Path(__file__).resolve().parents[2]
            / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries/q2.rq"
        )
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            q2_path = root / "q2.rq"
            q2_path.write_bytes(retained_q2.read_bytes())
            ans_path = root / "answers.json"
            port = server.server_address[1]
            ba_script = str(SCRIPT.parents[1] / "bench-answers.py")

            for label, route, extra in (
                ("json_ordered", "/ordered", []),
                ("tsv_ordered", "/ordered", ["--stream-tsv"]),
                ("tsv_tie_swapped", "/tie-swapped", ["--stream-tsv"]),
                ("tsv_wrong_order", "/wrong-order", ["--stream-tsv"]),
            ):
                proc = subprocess.run(
                    [sys.executable, ba_script, f"127.0.0.1:{port}{route}", str(q2_path), str(ans_path), "q2", label, *extra],
                    capture_output=True, text=True, check=True,
                )
                self.assertEqual(proc.stdout.strip(), "3")

            ans = json.loads(ans_path.read_text())["q2"]
            # Exact parity between JSON and streamed TSV for rows and ORDER BY ?yr digest
            self.assertEqual(ans["tsv_ordered"]["rows"], ans["json_ordered"]["rows"])
            self.assertIn("order", ans["tsv_ordered"])
            self.assertEqual(ans["tsv_ordered"]["order"], ans["json_ordered"]["order"])
            self.assertTrue(ans["tsv_ordered"]["exact"].startswith("row-sha256-v1:"))
            self.assertEqual(ans["tsv_ordered"]["first_row"]["inproc"], "<urn:p1>")
            self.assertEqual(ans["tsv_ordered"]["last_row"]["inproc"], "<urn:p3>")

            # Tie-swapped rows keep identical multiset digests AND identical order digest
            self.assertEqual(ans["tsv_tie_swapped"]["exact"], ans["tsv_ordered"]["exact"])
            self.assertEqual(ans["tsv_tie_swapped"]["value"], ans["tsv_ordered"]["value"])
            self.assertEqual(ans["tsv_tie_swapped"]["order"], ans["tsv_ordered"]["order"])

            # Misordered rows keep identical multiset digests but produce a different order digest
            self.assertEqual(ans["tsv_wrong_order"]["value"], ans["tsv_ordered"]["value"])
            self.assertNotEqual(ans["tsv_wrong_order"]["order"], ans["tsv_ordered"]["order"])

    def test_q2_blank_node_streamed_tsv_canonicalizes_labels_and_detects_structure_changes(self):
        import http.server
        import json
        import subprocess
        import sys
        import threading

        xsd_dec = "http://www.w3.org/2001/XMLSchema#decimal"
        # Engine A: two papers sharing author _:a1 (1998) and one with _:a2 (2001)
        tsv_a = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t_:a1\t1998\t\"First\"\n"
            "<urn:p2>\t_:a1\t1998\t\n"
            "<urn:p3>\t_:a2\t2001\t\"Later\"\n"
        )
        # Engine B: isomorphic blank node graph with completely different labels
        tsv_b_renamed = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t_:genid_99\t1998\t\"First\"\n"
            "<urn:p2>\t_:genid_99\t1998\t\n"
            "<urn:p3>\t_:n7\t2001\t\"Later\"\n"
        )
        # Engine C: same structure with decimal spelling of 1998 (value matches, exact differs)
        tsv_c_decimal = (
            "?inproc\t?author\t?yr\t?abstract\n"
            f"<urn:p1>\t_:x1\t\"1998.0\"^^<{xsd_dec}>\t\"First\"\n"
            f"<urn:p2>\t_:x1\t\"1998.0\"^^<{xsd_dec}>\t\n"
            "<urn:p3>\t_:x2\t2001\t\"Later\"\n"
        )
        # Engine D: broken sharing (p1 and p2 given distinct blank nodes instead of one shared author)
        tsv_d_split = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t_:a1\t1998\t\"First\"\n"
            "<urn:p2>\t_:a3\t1998\t\n"
            "<urn:p3>\t_:a2\t2001\t\"Later\"\n"
        )
        # Engine E: blank node replaced with an IRI
        tsv_e_iri = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t<urn:a1>\t1998\t\"First\"\n"
            "<urn:p2>\t<urn:a1>\t1998\t\n"
            "<urn:p3>\t_:a2\t2001\t\"Later\"\n"
        )
        # Engine F: triple term remains unsupported
        tsv_f_triple = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t<< <urn:s> <urn:p> <urn:o> >>\t1998\t\"First\"\n"
        )
        # Engine G: non-bnode row differs in value while bnode rows match (exercises shared bnode hash path)
        tsv_g_mixed_value_a = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t_:a1\t1998\t\"First\"\n"
            "<urn:p2>\t<urn:named>\t1999\t\n"
        )
        tsv_g_mixed_value_b = (
            "?inproc\t?author\t?yr\t?abstract\n"
            "<urn:p1>\t_:z9\t1998\t\"First\"\n"
            f"<urn:p2>\t<urn:named>\t\"1999.0\"^^<{xsd_dec}>\t\n"
        )

        routes = {
            "/a": tsv_a,
            "/b": tsv_b_renamed,
            "/c": tsv_c_decimal,
            "/d": tsv_d_split,
            "/e": tsv_e_iri,
            "/f": tsv_f_triple,
            "/ga": tsv_g_mixed_value_a,
            "/gb": tsv_g_mixed_value_b,
        }

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                self.rfile.read(n)
                body = routes[self.path].encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/tab-separated-values")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        retained_q2 = (
            pathlib.Path(__file__).resolve().parents[2]
            / "docs/benchmarks/sp2bench/runs/2026-10-25-error-recovery-wally/raw/data/queries/q2.rq"
        )
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            q2_path = root / "q2.rq"
            q2_path.write_bytes(retained_q2.read_bytes())
            ans_path = root / "answers.json"
            port = server.server_address[1]
            ba_script = str(SCRIPT.parents[1] / "bench-answers.py")

            for label, route in (
                ("eng_a", "/a"),
                ("eng_b", "/b"),
                ("eng_c", "/c"),
                ("eng_d", "/d"),
                ("eng_e", "/e"),
                ("eng_f", "/f"),
                ("eng_ga", "/ga"),
                ("eng_gb", "/gb"),
            ):
                subprocess.run(
                    [sys.executable, ba_script, f"127.0.0.1:{port}{route}", str(q2_path), str(ans_path), "q2", label, "--stream-tsv"],
                    capture_output=True, text=True, check=True,
                )

            ans = json.loads(ans_path.read_text())["q2"]
            self.assertEqual(ans["eng_a"]["rows"], 3)
            self.assertTrue(ans["eng_a"]["exact"].startswith("row-sha256-v1:"))
            self.assertIn("order", ans["eng_a"])

            # Renamed blank nodes agree identically on exact, value, and order.
            self.assertEqual(ans["eng_b"]["exact"], ans["eng_a"]["exact"])
            self.assertEqual(ans["eng_b"]["value"], ans["eng_a"]["value"])
            self.assertEqual(ans["eng_b"]["order"], ans["eng_a"]["order"])

            # Decimal vs integer spelling differs in exact but matches in value and order.
            self.assertNotEqual(ans["eng_c"]["exact"], ans["eng_a"]["exact"])
            self.assertEqual(ans["eng_c"]["value"], ans["eng_a"]["value"])
            self.assertEqual(ans["eng_c"]["order"], ans["eng_a"]["order"])

            # Structural blank-node changes are caught.
            self.assertNotEqual(ans["eng_d"]["exact"], ans["eng_a"]["exact"])
            self.assertNotEqual(ans["eng_d"]["value"], ans["eng_a"]["value"])
            self.assertNotEqual(ans["eng_e"]["exact"], ans["eng_a"]["exact"])
            self.assertNotEqual(ans["eng_e"]["value"], ans["eng_a"]["value"])

            # Triple terms remain rejected.
            self.assertEqual(ans["eng_f"]["rows"], "error")
            self.assertEqual(ans["eng_f"]["failure_class"], "unsupported-stream-tsv")

            # Mixed non-bnode value difference + renamed bnode row shares refinement cleanly.
            self.assertNotEqual(ans["eng_ga"]["exact"], ans["eng_gb"]["exact"])
            self.assertEqual(ans["eng_ga"]["value"], ans["eng_gb"]["value"])

            # bench-record.py admits matching engines as agrees=True and flags split structure as False.
            rec_spec = importlib.util.spec_from_file_location("bench_record", SCRIPT.parents[1] / "bench-record.py")
            rec_mod = importlib.util.module_from_spec(rec_spec)
            rec_spec.loader.exec_module(rec_mod)
            subset = {"q2": {k: ans[k] for k in ("eng_a", "eng_b", "eng_d")}}
            fps = rec_mod.fingerprints(subset)
            self.assertIsNotNone(fps["q2", "eng_a"])
            self.assertTrue(fps["q2", "eng_a"]["agrees"])
            self.assertTrue(fps["q2", "eng_b"]["agrees"])
            self.assertFalse(fps["q2", "eng_d"]["agrees"])

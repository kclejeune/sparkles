"""Tests of scripts/bench-gate.py: gate records, the executor matrix converter and compare.

    python3 -m unittest discover -s scripts/bench-tests
"""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import copy
import json
import shutil
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
GATE = SCRIPTS / "bench-gate.py"


def run(*args):
    return subprocess.run([sys.executable, str(GATE), *map(str, args)], capture_output=True, text=True)


def native_complete(answer):
    """A positive fixture uses the real uncapped native count contract."""
    count = 1 if answer["queryType"] == "ASK" else len(answer.get("rows", []))
    meta = answer.setdefault("meta", {})
    meta.setdefault("sentRows", count)
    meta.setdefault("totalRows", count)
    return answer


def metrics_record(d, name, rows, threshold=0.05, scale="1"):
    src = Path(d) / f"{name}.jsonl"
    src.write_text("".join(json.dumps(r) + "\n" for r in rows))
    out = Path(d) / f"{name}.json"
    r = run("metrics", src, "--gate", "insn-screen", "--out", out, "--threshold", threshold,
            "--manifest", "commit=abc", "--manifest", "compilers=rustc version 1", "--manifest", "build_config={}", "--scale", scale)
    assert r.returncode == 0, r.stderr
    return out


class GateTests(unittest.TestCase):
    def test_native_digest_requires_complete_metadata_for_select_and_ask(self):
        for kind in ("SELECT", "ASK"):
            with tempfile.TemporaryDirectory() as d:
                query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
                query.write_text("SELECT ?x WHERE { ?s ?p ?x }" if kind == "SELECT" else "ASK { ?s ?p ?o }")
                base = native_complete({"queryType": kind, **(
                    {"vars": ["x"], "rows": [[{"type": "literal", "value": "one"}]]}
                    if kind == "SELECT" else {"boolean": False})})
                changes = [
                    lambda value: value.pop("meta"),
                    lambda value: value.update(meta=None),
                    lambda value: value.update(meta={}),
                    lambda value: value.update(error="failed"),
                    lambda value: value["meta"].update(error="failed"),
                ]
                for field in ("sentRows", "totalRows"):
                    changes.append(lambda value, field=field: value["meta"].pop(field))
                    for wrong in (None, True, False, 1.0, "1", -1, 0, 2):
                        changes.append(lambda value, field=field, wrong=wrong: value["meta"].update({field: wrong}))
                for status in ("stopped", "failed", "unknown", None, False):
                    changes.append(lambda value, status=status: value["meta"].update(status=status))
                for flag in (True, None, 0, "false"):
                    changes.append(lambda value, flag=flag: value["meta"].update(describeTruncated=flag))
                for index, change in enumerate(changes):
                    value = copy.deepcopy(base)
                    change(value)
                    answer.write_text(json.dumps(value))
                    result = run("native-digest", query, answer)
                    with self.subTest(kind=kind, case=index):
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "")
                        self.assertIn(str(answer), result.stderr)

    def test_native_digest_complete_results_preserve_fingerprints(self):
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            query.write_text("SELECT ?x WHERE { ?s ?p ?x }")
            base = native_complete({"queryType": "SELECT", "vars": ["x"], "rows": [[{"type": "literal", "value": "one"}]]})
            golden = "1 rows, schema 33bf2beb, distinct 1, 3fc6cab5c8664ec8\n"
            for metadata in ({}, {"status": "complete"}, {"describeTruncated": False}, {"timing": {"execMs": 999}}):
                value = copy.deepcopy(base)
                value["meta"].update(metadata)
                answer.write_text(json.dumps(value))
                result = run("native-digest", query, answer)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, golden)
            empty = native_complete({"queryType": "SELECT", "vars": ["x"], "rows": []})
            answer.write_text(json.dumps(empty))
            result = run("native-digest", query, answer)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(result.stdout.startswith("0 rows, "))

    def test_native_digest_checks_completion_before_reusing_row_cache(self):
        with tempfile.TemporaryDirectory() as d:
            query, data = Path(d) / "q.rq", Path(d) / "data.nt"
            query.write_text("SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 1")
            data.write_text('<urn:s> <urn:p> "one" .\n')
            good = native_complete({"queryType": "SELECT", "vars": ["s", "p", "o"], "rows": [[
                {"type": "uri", "value": "urn:s"}, {"type": "uri", "value": "urn:p"}, {"type": "literal", "value": "one"},
            ]]})
            first, bad, last = [Path(d) / name for name in ("first.json", "bad.json", "last.json")]
            first.write_text(json.dumps(good))
            last.write_text(json.dumps(good))
            broken = copy.deepcopy(good)
            broken["meta"].update(status="stopped", totalRows=None)
            bad.write_text(json.dumps(broken))
            expected = run("native-digest", query, first, "--data", data)
            result = run("native-digest", query, first, bad, last, "--data", data)
            self.assertEqual(expected.returncode, 0, expected.stderr)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, expected.stdout)
            self.assertIn(str(bad), result.stderr)

    def test_native_digest_binds_kind_after_sparql_prologue(self):
        prologues = (
            "", "\ufeff", "# ASK SELECT\n", "BASE <urn:SELECT#ASK>\n",
            "PREFIX ask: <urn:ASK>\n", "PREFIX select: <urn:SELECT>\n",
            "PREFIX : <urn:default>\nPREFIX 前綴: <urn:unicode>\n",
            "bAsE # SELECT\n <urn:ASK>\nPrEfIx # ASK\n ask: # SELECT\n <urn:SELECT>\n",
        )
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            for kind in ("SELECT", "ASK"):
                value = native_complete({"queryType": kind, **(
                    {"vars": ["x"], "rows": [[{"type": "literal", "value": "one"}]]}
                    if kind == "SELECT" else {"boolean": False})})
                answer.write_text(json.dumps(value))
                for prologue in prologues:
                    query.write_text(prologue + ("sElEcT ?x WHERE { ?s ?p ?x }" if kind == "SELECT" else "aSk { ?s ?p ?o }"))
                    result = run("native-digest", query, answer)
                    with self.subTest(kind=kind, prologue=prologue):
                        self.assertEqual(result.returncode, 0, result.stderr)
                    query.write_text(prologue + ("ASK { ?s ?p ?o }" if kind == "SELECT" else "SELECT ?x WHERE { ?s ?p ?x }"))
                    result = run("native-digest", query, answer)
                    with self.subTest(mismatch=kind, prologue=prologue):
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "")

    def test_native_digest_rejects_unreadable_and_unsupported_query_files(self):
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            query.write_text("SELECT ?x WHERE { ?s ?p ?x }")
            for text in (None, '{"queryType":"SELECT"'):
                if text is not None:
                    answer.write_text(text)
                result = run("native-digest", query, answer)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn(str(answer), result.stderr)
            answer.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": [], "rows": []})))
            for text in ("", "DESCRIBE <urn:s>", "CONSTRUCT {} WHERE {}", "PREFIX broken: SELECT ?x {}"):
                query.write_text(text)
                self.assertNotEqual(run("native-digest", query, answer).returncode, 0)

    def test_native_digest_prologue_iri_uses_ascii_control_boundary(self):
        # SPARQL IRIREF excludes U+0000..U+0020, not Unicode whitespace such as
        # U+00A0 and U+2003. UCHAR spellings are legal too and stay inside the IRI.
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            for kind in ("SELECT", "ASK"):
                body = "SELECT ?x WHERE { ?s ?p ?x }" if kind == "SELECT" else "ASK { ?s ?p ?o }"
                value = native_complete({"queryType": kind, **(
                    {"vars": ["x"], "rows": [[{"type": "literal", "value": "one"}]]}
                    if kind == "SELECT" else {"boolean": False})})
                answer.write_text(json.dumps(value))
                expected = "1 rows, schema 33bf2beb, distinct 1, 3fc6cab5c8664ec8\n" if kind == "SELECT" else "ask False\n"
                for declaration in ("BASE", "PREFIX ex:"):
                    for content in ("\u00a0", "\u2003", r"\u00A0", r"\U00002003"):
                        query.write_text(f"{declaration} <http://example.org/{content}> {body}")
                        result = run("native-digest", query, answer)
                        with self.subTest(kind=kind, declaration=declaration, content=repr(content)):
                            self.assertEqual(result.returncode, 0, result.stderr)
                            self.assertEqual(result.stdout, expected)
                    for content in (" ", "\n", "\x00", "\x1f"):
                        query.write_text(f"{declaration} <http://example.org/{content}> {body}")
                        result = run("native-digest", query, answer)
                        with self.subTest(kind=kind, declaration=declaration, forbidden=repr(content)):
                            self.assertNotEqual(result.returncode, 0)
                            self.assertEqual(result.stdout, "")
                    query.write_text(f"{declaration} <http://example.org/unclosed {body}")
                    result = run("native-digest", query, answer)
                    with self.subTest(kind=kind, declaration=declaration, missing_delimiter=True):
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, "")

    def test_native_digest_refuses_directional_literals(self):
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            query.write_text("SELECT ?x WHERE { ?s ?p ?x }")
            for direction in ("ltr", "rtl", "up", None):
                answer.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": ["x"], "rows": [[{
                    "type": "literal", "value": "text", "xml:lang": "en", "its:dir": direction,
                }]]})))
                result = run("native-digest", query, answer)
                with self.subTest(direction=direction):
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("directional", result.stderr)

    def test_native_digest_rejects_graph_and_unknown_kinds(self):
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            query.write_text("SELECT ?s WHERE { ?s ?p ?o }")
            for kind in ("CONSTRUCT", "DESCRIBE", "UNKNOWN", None):
                answer.write_text(json.dumps({"queryType": kind, "triples": []}))
                result = run("native-digest", query, answer)
                with self.subTest(kind=kind):
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("SELECT and ASK", result.stderr)

    def test_native_digest_requires_an_actual_ask_boolean(self):
        with tempfile.TemporaryDirectory() as d:
            query, answer = Path(d) / "q.rq", Path(d) / "answer.json"
            query.write_text("ASK { ?s ?p ?o }")
            for value in (True, False):
                answer.write_text(json.dumps(native_complete({"queryType": "ASK", "boolean": value})))
                result = run("native-digest", query, answer)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), f"ask {value}")
            for value in (None, 0, 1, "false"):
                answer.write_text(json.dumps(native_complete({"queryType": "ASK", "boolean": value})))
                with self.subTest(value=value):
                    self.assertNotEqual(run("native-digest", query, answer).returncode, 0)

    def test_metrics_builds_a_versioned_record(self):
        with tempfile.TemporaryDirectory() as d:
            out = metrics_record(d, "a", [
                {"key": "x", "value": 10, "unit": "instructions", "better": "lower"},
                {"check": "x/single-thread", "ok": True, "detail": "0 ms"},
            ])
            rec = json.loads(out.read_text())
            self.assertEqual(rec["gate_record"], 1)
            self.assertEqual(rec["manifest"]["commit"], "abc")
            self.assertEqual(rec["settings"]["threshold"], 0.05)
            self.assertEqual(len(rec["metrics"]), 1)
            self.assertEqual(rec["checks"][0]["ok"], True)

    def test_duplicate_metrics_are_refused(self):
        with tempfile.TemporaryDirectory() as d:
            src = Path(d) / "m.jsonl"
            row = json.dumps({"key": "x", "value": 1, "unit": "ms", "better": "lower"})
            src.write_text(row + "\n" + row + "\n")
            r = run("metrics", src, "--gate", "incr", "--out", Path(d) / "r.json")
            self.assertEqual(r.returncode, 2)
            self.assertIn("duplicate", r.stderr)

    def test_compare_flags_a_slowdown_at_the_threshold(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [
                {"key": "slow", "value": 100, "unit": "ms", "better": "lower"},
                {"key": "same", "value": 100, "unit": "ms", "better": "lower"},
                {"key": "rate", "value": 100, "unit": "commits/s", "better": "higher"},
            ])
            cand = metrics_record(d, "cand", [
                {"key": "slow", "value": 105, "unit": "ms", "better": "lower"},
                {"key": "same", "value": 104, "unit": "ms", "better": "lower"},
                {"key": "rate", "value": 120, "unit": "commits/s", "better": "higher"},
            ])
            r = run("compare", base, cand)
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn("| slow | 100 | 105 | 1.050 | slower |", r.stdout)
            self.assertIn("| rate | 100 | 120 | 0.833 |  |", r.stdout)
            self.assertIn("1 flagged", r.stdout)
            self.assertEqual(run("compare", base, cand, "--threshold", "0.06").returncode, 0)
            self.assertEqual(run("compare", base, cand, "--keys", "same|rate").returncode, 0)

    def test_a_lower_rate_is_a_slowdown(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [{"key": "rate", "value": 100, "unit": "/s", "better": "higher"}])
            cand = metrics_record(d, "cand", [{"key": "rate", "value": 90, "unit": "/s", "better": "higher"}])
            r = run("compare", base, cand)
            self.assertEqual(r.returncode, 1)
            self.assertIn("1.111 | slower", r.stdout)

    def test_missing_metrics_and_failed_checks_fail(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [{"key": "a", "value": 1, "unit": "ms", "better": "lower"},
                                              {"key": "b", "value": 1, "unit": "ms", "better": "lower"}])
            cand = metrics_record(d, "cand", [{"key": "a", "value": 1, "unit": "ms", "better": "lower"}])
            r = run("compare", base, cand)
            self.assertEqual(r.returncode, 1)
            self.assertIn("| b | 1 |  |  | missing |", r.stdout)
            bad = metrics_record(d, "bad", [{"key": "a", "value": 1, "unit": "ms", "better": "lower"},
                                            {"key": "b", "value": 1, "unit": "ms", "better": "lower"},
                                            {"check": "answers", "ok": False}])
            r = run("compare", base, bad)
            self.assertEqual(r.returncode, 1)
            self.assertIn("Failed candidate checks: answers.", r.stdout)

    def test_short_queries_may_not_be_slower(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            res = root / "people-100000-threads-12" / "results"
            res.mkdir(parents=True)
            (root / "queries").mkdir()
            (root / "queries" / "q.rq").write_text("SELECT * WHERE { ?s ?p ?o }")
            (root / "manifest.txt").write_text("host: forge\ncompilers: rustc version 1\nbuild config: {}\n")
            res.joinpath("answers.tsv").write_text("A\tq\t1\tx\nB\tq\t1\tx\n")
            def record(name, value):
                rows = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
                rows += [f"1\t1\t{v}\tq\t1\t{value}\t{value}" for v in "AB"]
                res.joinpath("samples.tsv").write_text("\n".join(rows) + "\n")
                out = Path(d) / f"{name}.json"
                self.assertEqual(run("executors", root, "--out", out).returncode, 0)
                return out
            base, cand = record("base", 0.100), record("cand", 0.104)
            r = run("compare", base, cand)
            self.assertEqual(r.returncode, 1)
            self.assertIn("slower, short", r.stdout)

    def test_process_ranges_must_separate(self):
        with tempfile.TemporaryDirectory() as d:
            def runs(name, values):
                files = []
                for i, v in enumerate(values):
                    f = Path(d) / f"{name}{i}.jsonl"
                    f.write_text(json.dumps({"key": "x", "value": v, "unit": "instructions", "better": "lower"}) + "\n"
                                 + json.dumps({"check": "x/result", "ok": True, "fingerprint": "7"}) + "\n")
                    files.append(f)
                out = Path(d) / f"{name}.json"
                r = run("metrics", *files, "--gate", "insn-screen", "--out", out, "--threshold", 0,
                        "--manifest", "compilers=rustc version 1", "--manifest", "build_config={}")
                self.assertEqual(r.returncode, 0, r.stderr)
                return out
            base = runs("base", [100, 103, 101])
            rec = json.loads(base.read_text())
            self.assertEqual(rec["metrics"][0]["value"], 101)
            self.assertEqual(rec["metrics"][0]["range"], [100, 103])
            self.assertEqual(rec["settings"]["processes"], 3)
            self.assertEqual(run("compare", base, runs("overlap", [102, 104, 103])).returncode, 0)
            self.assertEqual(run("compare", base, runs("apart", [104, 105, 104])).returncode, 1)

    def test_floor_skips_short_baselines(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [{"key": "tiny", "value": 0.1, "unit": "ms", "better": "lower"}])
            cand = metrics_record(d, "cand", [{"key": "tiny", "value": 0.2, "unit": "ms", "better": "lower"}])
            self.assertEqual(run("compare", base, cand).returncode, 1)
            self.assertEqual(run("compare", base, cand, "--floor", "0.3").returncode, 0)

    def test_unknown_record_versions_are_refused(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [{"key": "a", "value": 1, "unit": "ms", "better": "lower"}])
            rec = json.loads(base.read_text())
            rec["gate_record"] = 2
            future = Path(d) / "future.json"
            future.write_text(json.dumps(rec))
            r = run("compare", base, future)
            self.assertEqual(r.returncode, 2)
            self.assertIn("unknown gate record version 2", r.stderr)

    def test_zero_is_an_improvement_in_the_better_direction(self):
        with tempfile.TemporaryDirectory() as d:
            base = metrics_record(d, "base", [{"key": "fallbacks", "value": 30, "unit": "q", "better": "lower"},
                                              {"key": "passed", "value": 0, "unit": "t", "better": "higher"}])
            good = metrics_record(d, "good", [{"key": "fallbacks", "value": 0, "unit": "q", "better": "lower"},
                                              {"key": "passed", "value": 5, "unit": "t", "better": "higher"}])
            bad = metrics_record(d, "bad", [{"key": "fallbacks", "value": 31, "unit": "q", "better": "lower"},
                                             {"key": "passed", "value": 0, "unit": "t", "better": "higher"}])
            self.assertEqual(run("compare", base, good).returncode, 0)
            zero = metrics_record(d, "zero", [{"key": "fallbacks", "value": 0, "unit": "q", "better": "lower"},
                                              {"key": "passed", "value": 0, "unit": "t", "better": "higher"}])
            self.assertEqual(run("compare", zero, bad).returncode, 1)
            self.assertIn("inf | slower", run("compare", zero, bad).stdout)

    def test_different_workloads_are_refused(self):
        with tempfile.TemporaryDirectory() as d:
            m = [{"key": "a", "value": 1, "unit": "ms", "better": "lower"}]
            base = metrics_record(d, "base", m, scale="20000 items")
            small = metrics_record(d, "small", m, scale="2000 items")
            r = run("compare", base, small)
            self.assertEqual(r.returncode, 2)
            self.assertIn("scale", r.stderr)
            self.assertEqual(run("compare", base, small, "--allow-different").returncode, 0)
            units = metrics_record(d, "units", [{"key": "a", "value": 1, "unit": "s", "better": "lower"}],
                                   scale="20000 items")
            self.assertIn("metric a", run("compare", base, units).stderr)

    def test_changed_fingerprints_fail(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"key": "a", "value": 1, "unit": "ms", "better": "lower"}
            base = metrics_record(d, "base", [m, {"check": "q/answer", "ok": True, "fingerprint": "1 rows, x"}])
            same = metrics_record(d, "same", [m, {"check": "q/answer", "ok": True, "fingerprint": "1 rows, x"}])
            wrong = metrics_record(d, "wrong", [m, {"check": "q/answer", "ok": True, "fingerprint": "0 rows, y"}])
            self.assertEqual(run("compare", base, same).returncode, 0)
            r = run("compare", base, wrong)
            self.assertEqual(r.returncode, 1)
            self.assertIn("Changed from the baseline: q/answer", r.stdout)

    def test_executors_reads_each_cell_and_checks_answers(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            (root / "people-100000-threads-1" / "results").mkdir(parents=True)
            (root / "manifest.txt").write_text("host: forge\nbinary commit: abc\nstarted: t0\n")
            res = root / "people-100000-threads-1" / "results"
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            for v, wall in (("A", 2.0), ("B", 1.0)):
                for rep in range(3):
                    lines.append(f"1\t1\t{v}\tcount-all\t{rep}\t{wall / 2}\t{wall + rep * 0.1}")
                    lines.append(f"1\t1\t{v}\tminus\t{rep}\t1\t3")
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            res.joinpath("answers.tsv").write_text(
                "A\tcount-all\t1\tx\nB\tcount-all\t1\tx\nA\tminus\t1\ty\nB\tminus\t1\tz\n")
            out = Path(d) / "record.json"
            r = run("executors", root, "--out", out)
            self.assertEqual(r.returncode, 0, r.stderr)
            rec = json.loads(out.read_text())
            keys = {m["key"]: m for m in rec["metrics"]}
            self.assertEqual(keys["1.05m-1t/eager/count-all/wall"]["value"], 2.1)
            self.assertEqual(keys["1.05m-1t/streaming/count-all/wall"]["value"], 1.1)
            self.assertEqual(keys["1.05m-1t/eager/count-all/exec"]["value"], 1.0)
            self.assertEqual(len(keys["1.05m-1t/streaming/minus/exec"]["samples"]), 3)
            self.assertEqual(rec["settings"]["short_below"], 0.3)
            fps = {c["name"]: c.get("fingerprint") for c in rec["checks"]}
            self.assertEqual(fps["1.05m-1t/count-all/answers"], "1 rows, x")
            checks = {c["name"]: c["ok"] for c in rec["checks"]}
            self.assertTrue(checks["1.05m-1t/count-all/answers"])
            self.assertFalse(checks["1.05m-1t/minus/answers"])
            self.assertIn("| count-all | 2.100 | 1.100 | 0.524 |", r.stdout)
            self.assertIn("minus (answers differ)", r.stdout)

    def test_unordered_limit_answers_agree_on_counts(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            res = root / "people-100000-threads-1" / "results"
            res.mkdir(parents=True)
            (root / "queries").mkdir()
            (root / "queries" / "export.rq").write_text("SELECT * WHERE { ?s ?p ?o } LIMIT 5\n")
            (root / "manifest.txt").write_text("host: forge\ncompilers: rustc version 1\nbuild config: {}\n")
            res.joinpath("samples.tsv").write_text(
                "round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                "1\t1\tA\texport\t0\t1\t2\n1\t1\tB\texport\t0\t1\t2\n")
            res.joinpath("answers.tsv").write_text("A\texport\t5\tx\nB\texport\t5\ty\n")
            out = Path(d) / "record.json"
            self.assertEqual(run("executors", root, "--out", out).returncode, 0)
            rec = json.loads(out.read_text())
            self.assertEqual([(c["ok"], c["fingerprint"]) for c in rec["checks"]], [(True, "5 rows")])
            self.assertEqual(run("compare", out, out).returncode, 0)
            # one mode repeating a row keeps the count but not the distinct rows
            res.joinpath("answers.tsv").write_text(
                "A\texport\t5\tx\tdistinct:5\nB\texport\t5\ty\tdistinct:1\n")
            self.assertEqual(run("executors", root, "--out", out).returncode, 0)
            rec = json.loads(out.read_text())
            self.assertEqual([(c["ok"], c["fingerprint"]) for c in rec["checks"]], [(False, "5 rows, distinct:5")])

    def test_baseline_checks_must_be_in_the_candidate(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"key": "a", "value": 1, "unit": "ms", "better": "lower"}
            base = metrics_record(d, "base", [m, {"check": "a/result", "ok": True, "detail": "7"}])
            bare = metrics_record(d, "bare", [m])
            r = run("compare", base, bare)
            self.assertEqual(r.returncode, 1)
            self.assertIn("lacks: a/result", r.stdout)

    def test_another_compiler_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            m = [{"key": "a", "value": 1, "unit": "ms", "better": "lower"}]
            base = metrics_record(d, "base", m)
            rec = json.loads(base.read_text())
            rec["manifest"]["compilers"] = "GCC: (GNU) 16; rustc version 1"
            other = Path(d) / "other.json"
            other.write_text(json.dumps(rec))
            r = run("compare", base, other)
            self.assertEqual(r.returncode, 2)
            self.assertIn("manifest compilers", r.stderr)
            del rec["manifest"]["compilers"]
            other.write_text(json.dumps(rec))
            r = run("compare", base, other)
            self.assertEqual(r.returncode, 2)
            self.assertIn("compilers: unknown in the candidate", r.stderr)
            rec = json.loads(base.read_text())
            rec["manifest"]["build_config"] = '{"env":{"CARGO_PROFILE_RELEASE_LTO":"off"}}'
            other.write_text(json.dumps(rec))
            self.assertIn("manifest build_config", run("compare", base, other).stderr)
            del rec["manifest"]["build_config"]
            other.write_text(json.dumps(rec))
            self.assertIn("build_config: unknown in the candidate", run("compare", base, other).stderr)

    def test_records_are_validated_when_read(self):
        with tempfile.TemporaryDirectory() as d:
            m = [{"key": "a", "value": 1, "unit": "ms", "better": "lower"}]
            base = metrics_record(d, "base", m)
            bad = Path(d) / "bad.json"
            bad.write_text(base.read_text().replace('"value": 1', '"value": NaN'))
            self.assertEqual(run("compare", base, bad).returncode, 2)
            rec = json.loads(base.read_text())
            rec["metrics"].append(dict(rec["metrics"][0]))
            bad.write_text(json.dumps(rec))
            r = run("compare", base, bad)
            self.assertEqual(r.returncode, 2)
            self.assertIn("duplicate metric", r.stderr)

    def test_processes_must_agree_on_units_and_report_once(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = Path(d) / "a.jsonl", Path(d) / "b.jsonl"
            a.write_text(json.dumps({"key": "x", "value": 100, "unit": "ms", "better": "lower"}) + "\n")
            b.write_text(json.dumps({"key": "x", "value": 100, "unit": "s", "better": "lower"}) + "\n")
            r = run("metrics", a, b, "--gate", "incr", "--out", Path(d) / "r.json")
            self.assertEqual(r.returncode, 2)
            self.assertIn("units", r.stderr)
            b.write_text(a.read_text() * 2)
            r = run("metrics", a, b, "--gate", "incr", "--out", Path(d) / "r.json")
            self.assertEqual(r.returncode, 2)
            self.assertIn("twice", r.stderr)

    def test_w3c_known_failures_pass(self):
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "out.log"
            log.write_text(
                "Geo (streaming): 37 passed, 7 failed, 0 skipped (44 tests)\n"
                "Geo (streaming): 0 queries needed eager fallback\n"
                "Geo (streaming): 7 known failures, 0 unexpected failures\n"
                "test result: ok. 1 passed\n")
            out = Path(d) / "r.json"
            self.assertEqual(run("w3c", log, "--out", out).returncode, 0)
            self.assertEqual(run("compare", out, out).returncode, 0)
            log.write_text(log.read_text().replace("7 known failures, 0 unexpected", "6 known failures, 1 unexpected"))
            bad = Path(d) / "bad.json"
            run("w3c", log, "--out", bad)
            self.assertEqual(run("compare", out, bad).returncode, 1)

    def test_keys_select_metrics_but_not_checks(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"key": "q1", "value": 1, "unit": "ms", "better": "lower"}
            base = metrics_record(d, "base", [m, {"check": "q1/answer", "ok": True, "fingerprint": "1 rows, x"}])
            wrong = metrics_record(d, "wrong", [m, {"check": "q1/answer", "ok": True, "fingerprint": "0 rows, y"}])
            self.assertEqual(run("compare", base, wrong, "--keys", "^q1$").returncode, 1)

    def test_a_malformed_process_check_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = Path(d) / "a.jsonl", Path(d) / "b.jsonl"
            a.write_text(json.dumps({"check": "c", "ok": True}) + "\n")
            b.write_text(json.dumps({"check": "c", "ok": "false"}) + "\n")
            r = run("metrics", a, b, "--gate", "incr", "--out", Path(d) / "r.json")
            self.assertEqual(r.returncode, 2)
            self.assertIn("ok must be", r.stderr)

    def test_order_digests_respect_ties_and_order(self):
        with tempfile.TemporaryDirectory() as d:
            q = Path(d) / "q.rq"
            q.write_text("SELECT ?p ?n WHERE { ?p <name> ?n } ORDER BY ?n")
            def digest(rows):
                t = Path(d) / "a.tsv"
                t.write_text("?p\t?n\n" + "".join(f"{p}\t{n}\n" for p, n in rows))
                return run("order-digest", q, t).stdout.strip()
            a = digest([("<a>", '"x"'), ("<b>", '"x"'), ("<c>", '"y"')])
            self.assertEqual(a, digest([("<b>", '"x"'), ("<a>", '"x"'), ("<c>", '"y"')]))
            self.assertNotEqual(a, digest([("<c>", '"y"'), ("<a>", '"x"'), ("<b>", '"x"')]))
            # an expression key orders every row
            q.write_text("SELECT ?p ?a WHERE { ?p <age> ?a } ORDER BY DESC(ABS(?a - 50)) ?p LIMIT 10")
            e = digest([("<a>", "90"), ("<b>", "10"), ("<c>", "50")])
            self.assertTrue(e.startswith("rows:"))
            self.assertNotEqual(e, digest([("<c>", "50"), ("<b>", "10"), ("<a>", "90")]))
            q.write_text("SELECT ?p WHERE { ?p <age> ?a }")
            self.assertTrue(digest([("<a>", "90"), ("<a>", "90")]).startswith("distinct:1 schema:"))

    def test_executors_compares_the_order_of_ordered_answers(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            res = root / "people-100000-threads-1" / "results"
            res.mkdir(parents=True)
            (root / "manifest.txt").write_text("host: forge\ncompilers: rustc version 1\nbuild config: {}\n")
            res.joinpath("samples.tsv").write_text(
                "round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                "1\t1\tA\tsorted\t0\t1\t2\n1\t1\tB\tsorted\t0\t1\t2\n")
            res.joinpath("answers.tsv").write_text("A\tsorted\t3\tx\to1\nB\tsorted\t3\tx\to2\n")
            out = Path(d) / "record.json"
            self.assertEqual(run("executors", root, "--out", out).returncode, 0)
            rec = json.loads(out.read_text())
            self.assertEqual([(c["ok"], c["fingerprint"]) for c in rec["checks"]], [(False, "3 rows, x, order o1")])

    def test_compilers_come_from_the_elf_comment(self):
        with tempfile.TemporaryDirectory() as d:
            text = Path(d) / "t.txt"
            text.write_text("not ELF")
            self.assertEqual(run("compilers", text).returncode, 2)

    def test_build_config_sees_profile_overrides(self):
        env = dict(os.environ, CARGO_PROFILE_RELEASE_LTO="off")
        a = run("build-config", "--root", SCRIPTS.parent, "--cargo", "build").stdout
        b = subprocess.run([sys.executable, str(GATE), "build-config", "--root", str(SCRIPTS.parent), "--cargo", "build"],
                           capture_output=True, text=True, env=env).stdout
        self.assertIn('"release"', a)
        self.assertNotEqual(a, b)

    def test_build_config_reads_cargo_home_and_incremental(self):
        with tempfile.TemporaryDirectory() as d:
            home = Path(d) / "cargo"
            home.mkdir()
            (home / "config").write_text("[profile.release]\nopt-level = 0\n")
            env = dict(os.environ, CARGO_HOME=str(home))
            def config(**extra):
                return subprocess.run([sys.executable, str(GATE), "build-config", "--root", str(SCRIPTS.parent), "--cargo", "build"],
                                      capture_output=True, text=True, env=dict(env, **extra)).stdout
            a = config()
            self.assertIn('"opt-level":0', a)
            (home / "config").write_text("[profile.release]\nopt-level = 3\n")
            self.assertNotEqual(a, config())
            self.assertNotEqual(config(), config(CARGO_INCREMENTAL="1"))

    @unittest.skipUnless(__import__("shutil").which("mbx"), "needs mbx")
    def test_build_config_holds_the_boxington_policy(self):
        def config(**extra):
            return subprocess.run([sys.executable, str(GATE), "build-config", "--root", str(SCRIPTS.parent), "--cargo", "build"],
                                  capture_output=True, text=True, env=dict(os.environ, **extra)).stdout
        self.assertNotEqual(config(MBX_INCREMENTAL="off"), config(MBX_INCREMENTAL="on"))

    def test_build_config_reads_cargo_env_tables(self):
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "Cargo.toml").write_text("[profile.release]\nlto = true\n")
            (Path(d) / ".cargo").mkdir()
            cfg = Path(d) / ".cargo" / "config.toml"
            cfg.write_text('[env]\nCFLAGS = { value = "-O0", force = true }\n')
            a = run("build-config", "--root", d, "--cargo", "build").stdout
            cfg.write_text('[env]\nCFLAGS = { value = "-O3", force = true }\n')
            self.assertNotEqual(a, run("build-config", "--root", d, "--cargo", "build").stdout)

    def test_matrix_queries_must_match(self):
        with tempfile.TemporaryDirectory() as d:
            def record(name, text):
                root = Path(d) / name
                res = root / "people-100000-threads-1" / "results"
                res.mkdir(parents=True)
                (root / "queries").mkdir()
                (root / "queries" / "count-all.rq").write_text(text)
                (root / "manifest.txt").write_text("host: forge\ncompilers: rustc version 1\nbuild config: {}\n")
                res.joinpath("samples.tsv").write_text(
                    "round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                    "1\t1\tA\tcount-all\t0\t1\t2\n1\t1\tB\tcount-all\t0\t1\t2\n")
                res.joinpath("answers.tsv").write_text("A\tcount-all\t1\tx\nB\tcount-all\t1\tx\n")
                out = Path(d) / f"{name}.json"
                self.assertEqual(run("executors", root, "--out", out).returncode, 0)
                return out
            a = record("a", "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }")
            b = record("b", "SELECT (COUNT(?s) AS ?n) WHERE { ?s ?p ?o }")
            self.assertEqual(run("compare", a, a).returncode, 0)
            r = run("compare", a, b)
            self.assertEqual(r.returncode, 2)
            self.assertIn("queries_sha256", r.stderr)

    def test_timed_answers_must_agree_across_server_processes(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "run"
            res = root / "people-100000-threads-1" / "results"
            res.mkdir(parents=True)
            (root / "queries").mkdir()
            q = root / "queries" / "sorted.rq"
            q.write_text("SELECT ?p ?n WHERE { ?p <name> ?n } ORDER BY ?n")
            (root / "manifest.txt").write_text("host: forge\ncompilers: rustc version 1\nbuild config: {}\n")
            res.joinpath("samples.tsv").write_text(
                "round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                "1\t1\tA\tsorted\t0\t1\t2\n1\t2\tB\tsorted\t0\t1\t2\n")
            res.joinpath("answers.tsv").write_text("A\tsorted\t2\tx\tk\nB\tsorted\t2\tx\tk\n")
            def native(rows):
                f = Path(d) / "resp.json"
                f.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": ["p", "n"], "rows": [
                    [{"type": "uri", "value": p}, {"type": "literal", "value": n}] for p, n in rows]})))
                return run("native-digest", q, f).stdout.strip()
            good = native([("a", "x"), ("b", "y")])
            self.assertTrue(good.startswith("2 rows, "))
            self.assertNotEqual(good, native([("b", "y"), ("a", "x")]))
            f = Path(d) / "resp.json"
            body = json.loads(f.read_text())
            body["vars"] = ["p", "other"]
            f.write_text(json.dumps(body))
            self.assertNotEqual(run("native-digest", q, f).stdout.split(", ")[1], good.split(", ")[1])
            # an unordered LIMIT keeps the count and the schema
            limit = Path(d) / "limit.rq"
            limit.write_text("SELECT ?p ?n WHERE { ?p <name> ?n } LIMIT 2")
            renamed = run("native-digest", limit, f).stdout.strip()
            body["vars"] = ["p", "n"]
            f.write_text(json.dumps(body))
            plain = run("native-digest", limit, f).stdout.strip()
            self.assertNotEqual(",".join(renamed.split(",")[:2]), ",".join(plain.split(",")[:2]))
            body["vars"] = ["p"]
            f.write_text(json.dumps(body))
            self.assertFalse(run("native-digest", q, f).stdout.startswith("2 rows"))
            out = Path(d) / "record.json"
            res.joinpath("warm-answers.tsv").write_text(f"1\tA\tsorted\t{good}\n2\tB\tsorted\t{good}\n")
            self.assertEqual(run("executors", root, "--out", out).returncode, 0)
            checks = {c["name"]: c for c in json.loads(out.read_text())["checks"]}
            self.assertTrue(checks["1.05m-1t/sorted/timed-answers"]["ok"])
            # a wrong answer in an earlier timed repetition fails, though the last is right
            res.joinpath("warm-answers.tsv").write_text(
                f"1\tA\tsorted\t1\t0 rows, e\n1\tA\tsorted\t2\t{good}\n2\tB\tsorted\t1\t{good}\n")
            self.assertEqual(run("executors", root, "--out", out).returncode, 0)
            checks = {c["name"]: c for c in json.loads(out.read_text())["checks"]}
            self.assertFalse(checks["1.05m-1t/sorted/timed-answers"]["ok"])

    def test_runtime_switches_are_part_of_the_workload(self):
        with tempfile.TemporaryDirectory() as d:
            src = Path(d) / "m.jsonl"
            src.write_text(json.dumps({"key": "a", "value": 1, "unit": "ms", "better": "lower"}) + "\n")
            def record(name, **env):
                out = Path(d) / f"{name}.json"
                r = subprocess.run([sys.executable, str(GATE), "metrics", str(src), "--gate", "incr", "--out", str(out),
                                    "--manifest", "compilers=c", "--manifest", "build_config={}"],
                                   capture_output=True, text=True,
                                   env={k: v for k, v in dict(os.environ, **env).items()})
                self.assertEqual(r.returncode, 0, r.stderr)
                return out
            plain = record("plain")
            switched = record("switched", SPARKLES_DISABLE_OPTIMIZATIONS="metadata_counts")
            self.assertEqual(run("compare", plain, plain).returncode, 0)
            r = run("compare", plain, switched)
            self.assertEqual(r.returncode, 2)
            self.assertIn("runtime_env", r.stderr)

    def test_build_config_holds_the_cargo_arguments(self):
        a = run("build-config", "--root", SCRIPTS.parent, "--cargo", "build -p sparkles-server").stdout
        b = run("build-config", "--root", SCRIPTS.parent, "--cargo",
                "build -p sparkles-server --no-default-features --features fmt").stdout
        self.assertNotEqual(a, b)

    def test_a_baseline_with_failed_checks_is_refused(self):
        with tempfile.TemporaryDirectory() as d:
            m = {"key": "a", "value": 1, "unit": "ms", "better": "lower"}
            bad = metrics_record(d, "bad", [m, {"check": "q/answers", "ok": False, "fingerprint": "1 rows, x"}])
            good = metrics_record(d, "good", [m, {"check": "q/answers", "ok": True, "fingerprint": "1 rows, x"}])
            r = run("compare", bad, good)
            self.assertEqual(r.returncode, 2)
            self.assertIn("baseline has failed checks", r.stderr)

    def test_unordered_exports_must_be_triples_of_the_input(self):
        with tempfile.TemporaryDirectory() as d:
            data = Path(d) / "data.nt"
            data.write_text('<a> <p> "x"@en .\n<a> <q> "5"^^<http://www.w3.org/2001/XMLSchema#integer> .\n<b> <p> <c> .\n')
            q = Path(d) / "q.rq"
            q.write_text("PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 3")
            t = Path(d) / "a.tsv"
            t.write_text('?s\t?p\t?o\n<a>\t<p>\t"x"@en\n<a>\t<q>\t5\n')
            ok = run("order-digest", q, t, "--data", data).stdout.split()
            self.assertEqual((ok[0], ok[2]), ("distinct:2", "missing:0"))
            # a permuted header changes the schema
            t.write_text('?o\t?p\t?s\n<a>\t<p>\t"x"@en\n<a>\t<q>\t5\n')
            self.assertNotEqual(run("order-digest", q, t, "--data", data).stdout.split()[1], ok[1])
            t.write_text('?s\t?p\t?o\n<z>\t<p>\t"x"@en\n<a>\t<q>\t5\n')
            self.assertEqual(run("order-digest", q, t, "--data", data).stdout.split()[2], "missing:1")
            # a three-column answer that is not a triple export is not checked against the input
            oc = Path(d) / "oc.rq"
            oc.write_text("SELECT ?p ?o ?c WHERE { ?p <knows> ?o OPTIONAL { ?o <c> ?c } } LIMIT 3")
            t.write_text('?p\t?o\t?c\n<z>\t<y>\t<x>\n')
            self.assertNotIn("missing", run("order-digest", oc, t, "--data", data).stdout)
            f = Path(d) / "resp.json"
            def native(s_):
                f.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": ["s", "p", "o"], "rows": [
                    [{"type": "uri", "value": s_}, {"type": "uri", "value": "p"},
                     {"type": "literal", "value": "x", "xml:lang": "en"}]]})))
                return run("native-digest", q, f, "--data", data).stdout
            self.assertIn("missing 0", native("a"))
            self.assertIn("missing 1", native("z"))
            # several answers in one call give a line each, in order, and the check against
            # the input of a repeated answer still holds for a changed one between them
            files = []
            for i, s_ in enumerate(["a", "z", "a"]):
                g = Path(d) / f"timed-{i}.json"
                g.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": ["s", "p", "o"], "rows": [
                    [{"type": "uri", "value": s_}, {"type": "uri", "value": "p"},
                     {"type": "literal", "value": "x", "xml:lang": "en"}]],
                    "meta": {"timing": {"execMs": i}}})))
                files.append(g)
            files.append(Path(d) / "absent.json")
            result = run("native-digest", q, *files, "--data", data)
            lines = result.stdout.splitlines()
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(len(lines), 3)
            self.assertEqual(lines[0], lines[2])
            self.assertIn("missing 0", lines[0])
            self.assertIn("missing 1", lines[1])
            self.assertIn(str(files[3]), result.stderr)
            self.assertIn("unreadable", result.stderr)
            # values that hold the delimiters of a tab-joined encoding cannot make another
            # answer's rows look alike, nor share its check against the input
            u = lambda v: {"type": "uri", "value": v}
            lit = lambda v: {"type": "literal", "value": v}
            rows_a = [[u("a"), u("p"), lit("x")], [u("b"), u("p"), lit("y||\nuri|c||\turi|p||\tliteral|z")]]
            rows_b = [[u("a"), u("p"), lit("x||\nuri|b||\turi|p||\tliteral|y")], [u("c"), u("p"), lit("z")]]
            pair = []
            for name, rows in (("ca", rows_a), ("cb", rows_b)):
                g = Path(d) / f"{name}.json"
                g.write_text(json.dumps(native_complete({"queryType": "SELECT", "vars": ["s", "p", "o"], "rows": rows})))
                pair.append(g)
            alone = [run("native-digest", q, g, "--data", data).stdout.strip() for g in pair]
            both = run("native-digest", q, *pair, "--data", data).stdout.splitlines()
            self.assertEqual(both, alone)
            self.assertNotEqual(alone[0].split(", ")[-1], alone[1].split(", ")[-1])

    def test_cell_summary_reads_order_digests(self):
        # a matrix cell's answers.tsv has a fifth column of order digests
        with tempfile.TemporaryDirectory() as d:
            res = Path(d) / "results"
            res.mkdir()
            res.joinpath("samples.tsv").write_text(
                "round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms\n"
                "1\t1\tA\tsorted\t1\t1\t2\n1\t2\tB\tsorted\t1\t1\t2\n")
            res.joinpath("answers.tsv").write_text("A\tsorted\t2\tx\tkeys:k\nB\tsorted\t2\tx\tkeys:j\n")
            r = subprocess.run([sys.executable, str(SCRIPTS / "screen-query-summary.py"), d],
                               capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("Answers differ or failed for: sorted", r.stdout)

    def test_cell_summary_reads_one_pair_of_a_queue(self):
        # a base A and two tips B and C, with C 20% slower than A and B as fast as A
        with tempfile.TemporaryDirectory() as d:
            res = Path(d) / "results"
            res.mkdir()
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            epoch = 0
            for rnd in (1, 2):
                for v in "ABCCBA":
                    epoch += 1
                    for rep in (1, 2):
                        x = {"A": 1.0, "B": 1.0, "C": 1.2}[v] * (1 + 0.001 * epoch)
                        lines.append(f"{rnd}\t{epoch}\t{v}\tq\t{rep}\t{x}\t{x + 1}")
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            res.joinpath("answers.tsv").write_text("A\tq\t1\tx\nB\tq\t1\tx\nC\tq\t1\ty\n")
            summary = SCRIPTS / "screen-query-summary.py"
            r = subprocess.run([sys.executable, str(summary), "--pair", "A,C", d], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("Variant A is A and variant C is B", r.stdout)
            self.assertIn("Answers differ or failed for: q", r.stdout)
            s = json.loads((Path(d) / "summary-A-C.json").read_text())
            self.assertAlmostEqual(s["queries"]["q"]["exec_ms"]["ratio"], 1.2, places=2)
            self.assertTrue(s["validity"]["valid"])
            self.assertEqual(s["pair"], {"A": "A", "B": "C"})
            r = subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, text=True)
            self.assertIn("same sorted TSV answers", r.stdout)
            s = json.loads((Path(d) / "summary-A-B.json").read_text())
            self.assertAlmostEqual(s["queries"]["q"]["exec_ms"]["ratio"], 1.0, places=2)
            # C's other answer to q stops the pair A,B too, since every arm of a run must agree
            self.assertEqual(subprocess.run([sys.executable, str(summary), "--check",
                                             str(Path(d) / "summary-A-B.json"), "first"]).returncode, 1)
            r = subprocess.run([sys.executable, str(summary), "--pair", "A,A", d], capture_output=True, text=True)
            self.assertIn("two different variants", r.stderr)

    def test_cell_summary_refuses_incomplete_comparisons(self):
        summary = SCRIPTS / "screen-query-summary.py"
        with tempfile.TemporaryDirectory() as d:
            res = Path(d) / "results"
            res.mkdir()
            res.joinpath("answers.tsv").write_text(
                "".join(f"{v}\t{q}\t1\tx\n" for v in "AB" for q in ("q", "r", "control", "tiny")))
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            for epoch, v in enumerate("ABBA", 1):
                lines.append(f"1\t{epoch}\t{v}\tq\t1\t1.0\t2")
                # every B request of r failed
                lines.append(f"1\t{epoch}\t{v}\tr\t1\t" + ("error\terror" if v == "B" else "1.0\t2"))
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            out = subprocess.run([sys.executable, str(summary), d], capture_output=True, text=True).stdout
            self.assertIn("No timings of both variants for: r", out)
            s = json.loads((Path(d) / "summary.json").read_text())
            self.assertEqual(s["missing"], ["r"])
            self.assertEqual(s["errors"], {"r B": 2})
            self.assertTrue(s["validity"]["valid"])
            self.assertEqual(subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / "summary.json"),
                                             "first"]).returncode, 1)
            # one server process of B gives no spread to judge
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            for epoch, v in enumerate("ABA", 1):
                lines.append(f"1\t{epoch}\t{v}\tq\t1\t1.0\t2")
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            out = subprocess.run([sys.executable, str(summary), d], capture_output=True, text=True).stdout
            self.assertIn("INVALID: a query has a variant with one server process", out)
            self.assertEqual(subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / "summary.json"),
                                             "first"]).returncode, 1)
            # a query under 0.3 ms takes no part in the spread, but with every request but one
            # of each variant failed, one server process per variant still cannot decide it
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            for rnd in (1, 2):
                for i, v in enumerate("ABBA"):
                    epoch = 4 * (rnd - 1) + i + 1
                    lines.append(f"{rnd}\t{epoch}\t{v}\tcontrol\t1\t1.0\t2")
                    lines.append(f"{rnd}\t{epoch}\t{v}\ttiny\t1\t" + ("0.1\t0.2" if epoch in (1, 2) else "error\terror"))
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            out = subprocess.run([sys.executable, str(summary), d], capture_output=True, text=True).stdout
            s = json.loads((Path(d) / "summary.json").read_text())
            self.assertTrue(s["validity"]["valid"])
            self.assertEqual(s["thin"], ["tiny"])
            self.assertIn("fewer than two server processes of a variant for: tiny", out)
            for kind, flagged in (("first", ""), ("rerun", "tiny")):
                self.assertEqual(subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / "summary.json"),
                                                 kind, flagged]).returncode, 1, kind)
            self.assertEqual(subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / "summary.json"),
                                             "rerun", "control"]).returncode, 0)
            # a summary written before the epoch counts is refused with a way out
            old = json.loads((Path(d) / "summary.json").read_text())
            for q in old["queries"].values():
                for m in q.values():
                    m.pop("epochs_a"), m.pop("epochs_b")
            (Path(d) / "old.json").write_text(json.dumps(old))
            r = subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / "old.json"), "rerun", "control"],
                               capture_output=True, text=True)
            self.assertEqual(r.returncode, 1)
            self.assertIn("Regenerate it with screen-query-summary.py", r.stderr)

    def test_cell_summary_refuses_answers_that_differ_fail_or_are_missing(self):
        summary = SCRIPTS / "screen-query-summary.py"

        def check(d, name, kind, flagged=""):
            return subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / name), kind, flagged],
                                  capture_output=True, text=True)

        with tempfile.TemporaryDirectory() as d:
            res = Path(d) / "results"
            res.mkdir()
            # a quiet run of A, B and C, where every query takes 1 ms in each
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            epoch = 0
            for rnd in (1, 2):
                for v in "ABCCBA":
                    epoch += 1
                    for q in ("p", "q"):
                        lines.append(f"{rnd}\t{epoch}\t{v}\t{q}\t1\t1.0\t2")
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            cases = {
                # the equal-answer control decides
                "same": ("A\tp\t1\tx\nA\tq\t1\ty\nB\tp\t1\tx\nB\tq\t1\ty\n", {"p": "same", "q": "same"}, 0),
                # one COUNT(*) answer of B differs
                "differ": ("A\tp\t1\tx\nA\tq\t1\ty\nB\tp\t1\tx\nB\tq\t1\tz\n", {"p": "same", "q": "differ"}, 1),
                # every answer check failed
                "failed": ("A\tp\terror\terror\nA\tq\terror\terror\nB\tp\terror\terror\nB\tq\terror\terror\n",
                           {"p": "failed", "q": "failed"}, 1),
                # an empty order digest of both variants is a failed check, not an equal answer
                "empty": ("A\tp\t1\tx\t\nA\tq\t1\ty\t-\nB\tp\t1\tx\t\nB\tq\t1\ty\t-\n", {"p": "failed", "q": "same"}, 1),
                # B's answer rows are absent
                "missing": ("A\tp\t1\tx\nA\tq\t1\ty\n", {"p": "missing", "q": "missing"}, 1),
                # an empty TSV response counts -1 rows, and the same malformed record of both
                # variants is a failed check
                "negative": ("A\tp\t-1\te3b0\nA\tq\t1\ty\nB\tp\t-1\te3b0\nB\tq\t1\ty\n", {"p": "failed", "q": "same"}, 1),
                "nonnumeric": ("A\tp\tmany\tx\nA\tq\t1\ty\nB\tp\tmany\tx\nB\tq\t1\ty\n", {"p": "failed", "q": "same"}, 1),
                "extra": ("A\tp\t1\tx\t-\tz\nA\tq\t1\ty\nB\tp\t1\tx\t-\tz\nB\tq\t1\ty\n", {"p": "failed", "q": "same"}, 1),
            }
            for name, (rows, status, rc) in cases.items():
                # C answers as A does, so that only the pair decides here
                c = "".join("C" + line[1:] + "\n" for line in rows.splitlines() if line.startswith("A"))
                res.joinpath("answers.tsv").write_text(rows + c)
                out = subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, text=True)
                self.assertEqual(out.returncode, 0, out.stderr)
                s = json.loads((Path(d) / "summary-A-B.json").read_text())
                self.assertTrue(s["validity"]["valid"], name)
                self.assertEqual(s["answers"], status, name)
                self.assertEqual("same sorted TSV answers" in out.stdout, rc == 0, name)
                r = check(d, "summary-A-B.json", "first")
                self.assertEqual(r.returncode, rc, name)
                if rc:
                    self.assertIn("answer", r.stderr, name)
                # a rerun of q is judged by q's answers, and a rerun of p by p's
                self.assertEqual(check(d, "summary-A-B.json", "rerun", "q").returncode, int(status["q"] != "same"), name)
                self.assertEqual(check(d, "summary-A-B.json", "rerun", "p").returncode, int(status["p"] != "same"), name)
            # in the same multi-variant run, C's other answer to p stops every pair, since the
            # arms of one run must all answer alike, and the pair with C names its own reason
            res.joinpath("answers.tsv").write_text(cases["same"][0] + "C\tp\t1\tother\nC\tq\t1\ty\n")
            for pair in ("A,B", "A,C"):
                subprocess.run([sys.executable, str(summary), "--pair", pair, d], capture_output=True, check=True)
            ab = json.loads((Path(d) / "summary-A-B.json").read_text())
            self.assertEqual((ab["answers"], ab["answers_all_arms"]), ({"p": "same", "q": "same"}, {"p": "differ", "q": "same"}))
            r = check(d, "summary-A-B.json", "first")
            self.assertEqual(r.returncode, 1)
            self.assertIn("the answers of the run's arms differ for p", r.stderr)
            self.assertEqual(check(d, "summary-A-B.json", "rerun", "q").returncode, 0)
            self.assertEqual(check(d, "summary-A-B.json", "rerun", "p").returncode, 1)
            self.assertEqual(json.loads((Path(d) / "summary-A-C.json").read_text())["answers"], {"p": "differ", "q": "same"})
            self.assertEqual(check(d, "summary-A-C.json", "first").returncode, 1)
            self.assertEqual(check(d, "summary-A-C.json", "rerun", "q").returncode, 0)
            # a staged query without a sample is still required, by its answers and timings
            (Path(d) / "queries").mkdir()
            for q in ("p", "q", "r"):
                (Path(d) / "queries" / f"{q}.rq").write_text("ASK {}\n")
            (Path(d) / "run.env").write_text("VARIANTS='A B C'\n")
            for extra in ("", "A\tr\terror\terror\nB\tr\terror\terror\nC\tr\terror\terror\n"):
                same = "".join(f"{v}\t{q}\t1\tx\n" for v in "ABC" for q in "pq")
                res.joinpath("answers.tsv").write_text(same + extra)
                subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, check=True)
                ab = json.loads((Path(d) / "summary-A-B.json").read_text())
                self.assertEqual(ab["answers"]["r"], "failed" if extra else "missing")
                self.assertEqual(ab["missing"], ["r"])
                self.assertEqual(check(d, "summary-A-B.json", "first").returncode, 1)
                self.assertEqual(check(d, "summary-A-B.json", "rerun", "p").returncode, 0)
            # the harness's own list of the queries it timed decides, as in bench-remote.sh's layout,
            # whose staged queries are not in the summarized directory
            shutil.rmtree(Path(d) / "queries")
            res.joinpath("queries.txt").write_text("p\nq\nr\n")
            res.joinpath("answers.tsv").write_text(same + "A\tr\terror\terror\nB\tr\terror\terror\nC\tr\terror\terror\n")
            subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, check=True)
            ab = json.loads((Path(d) / "summary-A-B.json").read_text())
            self.assertEqual((ab["answers"]["r"], ab["missing"]), ("failed", ["r"]))
            self.assertEqual(check(d, "summary-A-B.json", "first").returncode, 1)
            res.joinpath("queries.txt").unlink()
            # the last VARIANTS assignment counts, as in Bash, so a third arm that answers
            # differently is not hidden by an earlier one, and an arm with samples counts even
            # when run.env leaves it out
            res.joinpath("answers.tsv").write_text(cases["same"][0] + "C\tp\t1\tother\nC\tq\t1\ty\n")
            for env in ("VARIANTS='A B'\nVARIANTS='A B C'\n", "VARIANTS='A B'\n"):
                (Path(d) / "run.env").write_text(env)
                subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, check=True)
                ab = json.loads((Path(d) / "summary-A-B.json").read_text())
                self.assertEqual(ab["answers_all_arms"]["p"], "differ", env)
                self.assertEqual(check(d, "summary-A-B.json", "first").returncode, 1, env)
            # a summary written before the answer statuses is refused with a way out
            old = json.loads((Path(d) / "summary-A-B.json").read_text())
            old.pop("answers")
            (Path(d) / "old.json").write_text(json.dumps(old))
            r = check(d, "old.json", "first")
            self.assertEqual(r.returncode, 1)
            self.assertIn("Regenerate it with screen-query-summary.py", r.stderr)

    def test_cell_summary_reports_an_expected_answer_change_of_listed_queries_only(self):
        summary = SCRIPTS / "screen-query-summary.py"

        def check(d, name, kind, flagged=""):
            return subprocess.run([sys.executable, str(summary), "--check", str(Path(d) / name), kind, flagged],
                                  capture_output=True, text=True)

        with tempfile.TemporaryDirectory() as d:
            res = Path(d) / "results"
            res.mkdir()
            # a quiet run of A, B and C, where C runs A's binary under another client
            lines = ["round\tepoch\tvariant\tquery\trep\texec_ms\twall_ms"]
            epoch = 0
            for rnd in (1, 2):
                for v in "ABCCBA":
                    epoch += 1
                    for q in ("p", "q"):
                        lines.append(f"{rnd}\t{epoch}\t{v}\t{q}\t1\t1.0\t2")
            res.joinpath("samples.tsv").write_text("\n".join(lines) + "\n")
            res.joinpath("queries.txt").write_text("p\nq\n")
            (Path(d) / "run.env").write_text("VARIANTS='A B C'\nBINARY_OF_C=A\n")
            listed = "queries\tq\nreason\tthe fix of q's join returns the rows it lost\n"
            same_p = "A\tp\t1\tx\nB\tp\t1\tx\nC\tp\t1\tx\n"
            cases = {
                # B's answer to the listed query changes, and C, on A's binary, answers as A
                "changed": (listed, same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t1\ty\n", "changed", "changed", 0),
                # with no list, the same answers stop the run
                "unlisted": (None, same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t1\ty\n", "differ", "differ", 1),
                # a list without a reason excuses nothing
                "no reason": ("queries\tq\nreason\t\n", same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t1\ty\n", "differ", "differ", 1),
                # a listed query whose check failed is not a change
                "failed": (listed, same_p + "A\tq\t1\ty\nB\tq\terror\terror\nC\tq\t1\ty\n", "failed", "failed", 1),
                # a binary that gives two answers to the listed query disagrees with itself
                "unstable": (listed, same_p + "A\tq\t1\ty\nB\tq\t2\tz\nB\tq\t3\tw\nC\tq\t1\ty\n", "differ", "differ", 1),
                # C runs A's binary, so its other answer is not the expected change
                "client": (listed, same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t2\tz\n", "changed", "differ", 1),
                # a listed query whose answers stay the same is reported and decides
                "unchanged": (listed, same_p + "A\tq\t1\ty\nB\tq\t1\ty\nC\tq\t1\ty\n", "same", "same", 0),
            }
            for name, (expected, rows, pair_status, arms_status, rc) in cases.items():
                f = res / "expected-answer-change.txt"
                f.unlink(missing_ok=True)
                if expected is not None:
                    f.write_text(expected)
                res.joinpath("answers.tsv").write_text(rows)
                out = subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, text=True)
                self.assertEqual(out.returncode, 0, out.stderr)
                s = json.loads((Path(d) / "summary-A-B.json").read_text())
                self.assertEqual(s["answers"], {"p": "same", "q": pair_status}, name)
                self.assertEqual(s["answers_all_arms"], {"p": "same", "q": arms_status}, name)
                self.assertEqual(check(d, "summary-A-B.json", "first").returncode, rc, name)
                self.assertEqual(check(d, "summary-A-B.json", "rerun", "q").returncode, rc, name)
                self.assertEqual(check(d, "summary-A-B.json", "rerun", "p").returncode, 0, name)
                if name == "changed":
                    self.assertEqual(s["expected_answer_change"], {"queries": ["q"], "reason": "the fix of q's join returns the rows it lost",
                                                                   "changed": ["q"], "unchanged": []})
                    self.assertIn("Answers changed for q (A 1/y, B 2/z) as run.env expects: the fix of q's join returns the rows it lost.", out.stdout)
                if name == "no reason":
                    self.assertIn("gives no reason", out.stdout)
                    self.assertNotIn("expected_answer_change", s)
                if name == "unchanged":
                    self.assertEqual(s["expected_answer_change"]["unchanged"], ["q"])
                    self.assertIn("run.env expects the answers of q to change, but A and B answered them the same", out.stdout)
                # the pair of A with C, which runs A's binary, never excuses a difference
                subprocess.run([sys.executable, str(summary), "--pair", "A,C", d], capture_output=True, check=True)
                ac = json.loads((Path(d) / "summary-A-C.json").read_text())
                self.assertEqual(ac["answers"]["q"], "differ" if name == "client" else "same", name)
            # an unlisted query that also changes still stops the run, and a listed query
            # that the pass did not time is not reported
            res.joinpath("expected-answer-change.txt").write_text("queries\tq r\nreason\tthe fix\n")
            res.joinpath("answers.tsv").write_text("A\tp\t1\tx\nB\tp\t1\tw\nC\tp\t1\tx\nA\tq\t1\ty\nB\tq\t2\tz\nC\tq\t1\ty\n")
            subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, check=True)
            s = json.loads((Path(d) / "summary-A-B.json").read_text())
            self.assertEqual((s["answers"]["p"], s["answers"]["q"]), ("differ", "changed"))
            self.assertEqual(s["expected_answer_change"]["queries"], ["q"])
            r = check(d, "summary-A-B.json", "first")
            self.assertEqual(r.returncode, 1)
            self.assertIn("differ for p, so", r.stderr)
            # an empty BINARY_OF runs the variant's own binary, as in the harness, so C still
            # runs A's binary and its other answer is no expected change, first or on a rerun
            (Path(d) / "run.env").write_text("VARIANTS='A B C'\nBINARY_OF_A=''\nBINARY_OF_C=A\n")
            res.joinpath("expected-answer-change.txt").write_text(listed)
            res.joinpath("answers.tsv").write_text(same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t2\tz\n")
            for pair in ("A,B", "A,C"):
                subprocess.run([sys.executable, str(summary), "--pair", pair, d], capture_output=True, check=True)
            ab = json.loads((Path(d) / "summary-A-B.json").read_text())
            self.assertEqual(ab["answers_all_arms"]["q"], "differ")
            self.assertEqual(json.loads((Path(d) / "summary-A-C.json").read_text())["answers"]["q"], "differ")
            for name in ("summary-A-B.json", "summary-A-C.json"):
                self.assertEqual(check(d, name, "first").returncode, 1, name)
                self.assertEqual(check(d, name, "rerun", "q").returncode, 1, name)
            # the reason reaches the summary as the harness wrote it, quotes and all
            (Path(d) / "run.env").write_text("VARIANTS='A B C'\nBINARY_OF_C=A\n")
            why = '"JOIN" now returns the missing rows'
            res.joinpath("expected-answer-change.txt").write_text(f"queries\tq\nreason\t{why}\n")
            res.joinpath("answers.tsv").write_text(same_p + "A\tq\t1\ty\nB\tq\t2\tz\nC\tq\t1\ty\n")
            subprocess.run([sys.executable, str(summary), "--pair", "A,B", d], capture_output=True, check=True)
            self.assertEqual(json.loads((Path(d) / "summary-A-B.json").read_text())["expected_answer_change"]["reason"], why)


if __name__ == "__main__":
    unittest.main()

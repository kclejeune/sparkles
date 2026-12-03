"""Unit tests for ORE 2015 DL consistency and realization benchmarking and oracle
comparison (roadmap item 792):

- scripts/elk-compare/ore-dl.py (--task classification|consistency|realization)
- scripts/elk-compare/konclude.py (--task consistency|realization run & convert)
- scripts/elk-compare/dl-oracle.py (consistency & realization equivalence)
- scripts/elk-compare/ours-compare.py (--task consistency|realization judging)
- scripts/elk-compare/ore-dl-bench.py (CLI parsing, judging, aggregation, Markdown)

    PYTHONPATH=scripts/bench-tests python3 -m unittest test_ore_dl_tasks
"""

import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
ELK_DIR = ROOT / "scripts" / "elk-compare"
EX = "http://example.org/ore#"
THING = "http://www.w3.org/2002/07/owl#Thing"
NOTHING = "http://www.w3.org/2002/07/owl#Nothing"


def load_mod(name, filename):
    spec = importlib.util.spec_from_file_location(name, ELK_DIR / filename)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ORE = load_mod("ore_dl_792", "ore-dl.py")
KONCLUDE = load_mod("konclude_792", "konclude.py")
DL_ORACLE = load_mod("dl_oracle_792", "dl-oracle.py")
OURS = load_mod("ours_compare_792", "ours-compare.py")
BENCH = load_mod("ore_dl_bench_792", "ore-dl-bench.py")


class CliParsingTests(unittest.TestCase):
    def test_ore_dl_parser_accepts_all_tasks_and_rejects_unknown(self):
        ap = ORE.build_parser()
        for task in ("classification", "consistency", "realization", "instantiation"):
            args = ap.parse_args(["scan", "a.zip", "out.jsonl", "--task", task, "--jobs", "2"])
            self.assertEqual(args.task, task)
            self.assertEqual(args.jobs, 2)
        with self.assertRaises(SystemExit):
            ap.parse_args(["scan", "a.zip", "out.jsonl", "--task", "satisfiability"])

    def test_konclude_parser_supports_consistency_and_realization(self):
        ap = KONCLUDE.build_parser()
        a1 = ap.parse_args(["run", "--konclude", "/bin/k", "--task", "consistency", "--output", "c.txt", "in.ofn"])
        self.assertEqual(a1.task, "consistency")
        self.assertEqual(a1.output, "c.txt")
        a2 = ap.parse_args(["run", "--konclude", "/bin/k", "--task", "realization", "--realization", "r.ofn", "in.ofn"])
        self.assertEqual(a2.task, "realization")
        self.assertEqual(a2.realization, "r.ofn")
        a3 = ap.parse_args(["convert", "--task", "realization", "--input", "in.ofn", "raw.owx", "out.ofn"])
        self.assertEqual(a3.task, "realization")
        self.assertEqual(a3.input, "in.ofn")

    def test_dl_oracle_parser(self):
        ap = DL_ORACLE.build_parser()
        c = ap.parse_args(["consistency", "ref.txt", "other.txt"])
        self.assertEqual(c.task, "consistency")
        r = ap.parse_args(["realization", "--strict", "ref.ofn", "ours.real"])
        self.assertEqual(r.task, "realization")
        self.assertTrue(r.strict)

    def test_ore_dl_bench_parser_and_command_builders(self):
        ap = BENCH.build_parser()
        a = ap.parse_args([
            "run", "--task", "realization",
            "--sparkles", "/bin/el_classify",
            "--konclude", "/bin/Konclude",
            "--files-dir", "/tmp/files",
            "--out", "/tmp/out",
            "--threads", "1,4",
            "--rounds", "3",
            "--repeat", "2",
            "--no-scope",
            "ore_ont_1.owl",
        ])
        self.assertEqual(a.task, "realization")
        self.assertEqual(a.threads, [1, 4])
        self.assertEqual(a.rounds, 3)
        self.assertEqual(a.repeat, 2)
        self.assertTrue(a.no_scope)
        with self.assertRaises(SystemExit):
            ap.parse_args(["run", "--task", "realization", "--sparkles", "s", "--konclude", "k",
                           "--files-dir", "f", "--out", "o", "--threads", "0"])

        sc = BENCH.sparkles_command("/bin/el_classify", "realization", 4, 3, "in.owl", out_file="r.real")
        self.assertEqual(sc, ["/bin/el_classify", "--threads", "4", "--repeat", "3",
                              "--task", "realization", "--realization", "r.real", "in.owl"])
        sc_cls = BENCH.sparkles_command("/bin/el_classify", "classification", 1, 2, "in.owl", out_file="t.tax")
        self.assertEqual(sc_cls, ["/bin/el_classify", "--threads", "1", "--repeat", "2",
                                  "--taxonomy", "t.tax", "in.owl"])
        kc = BENCH.konclude_command("/bin/Konclude", "consistency", 1, "in.owl", out_file="c.cons")
        self.assertIn("--task", kc)
        self.assertIn("consistency", kc)
        self.assertIn("--output", kc)
        hc = BENCH.hermit_command("/bin/hermit-classify", "realization", "in.owl", out_file="h.ofn")
        self.assertEqual(hc, ["/bin/hermit-classify", "--task", "realization", "--threads", "1",
                              "--repeat", "1", "--realization", "h.ofn", "in.owl"])


class OreDlMultiTaskTests(unittest.TestCase):
    def _make_sample_zip(self, zip_path):
        header = "ore2015_filename,expressivity,owl2_el,owl2_ql,owl2_rl,logical_axiom_count,filesize\n"
        with zipfile.ZipFile(zip_path, "w") as z:
            z.writestr("pool_sample/files/o1.owl", "Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:A :B)\nClassAssertion(:A :i)\n)\n")
            z.writestr("pool_sample/files/o2.owl", "Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:A ObjectUnionOf(:B :C))\nClassAssertion(:A :i)\n)\n")
            z.writestr("pool_sample/files/o3.owl", "Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:A :B)\n)\n")
            for track, cls_rows, cons_rows, inst_rows in [
                ("dl", ["o1.owl,EL,true,false,true,2,80", "o2.owl,ALC,false,false,false,2,90"],
                       ["o1.owl,EL,true,false,true,2,80", "o2.owl,ALC,false,false,false,2,90"],
                       ["o1.owl,EL,true,false,true,2,80", "o2.owl,ALC,false,false,false,2,90"]),
                ("pure_dl", ["o2.owl,ALC,false,false,false,2,90"],
                            ["o2.owl,ALC,false,false,false,2,90"],
                            ["o2.owl,ALC,false,false,false,2,90"]),
                ("el", ["o3.owl,EL,true,false,true,1,60"],
                       ["o3.owl,EL,true,false,true,1,60"],
                       ["o3.owl,EL,true,false,true,1,60"]),
            ]:
                z.writestr(f"pool_sample/{track}/classification/metadata.csv", header + "\n".join(cls_rows) + "\n")
                z.writestr(f"pool_sample/{track}/consistency/metadata.csv", header + "\n".join(cons_rows) + "\n")
                z.writestr(f"pool_sample/{track}/instantiation/metadata.csv", header + "\n".join(inst_rows) + "\n")

    def test_scan_and_select_for_consistency_and_realization(self):
        with tempfile.TemporaryDirectory() as d:
            zpath = os.path.join(d, "ore.zip")
            self._make_sample_zip(zpath)
            for task_arg, canonical in [("consistency", "consistency"), ("realization", "realization"), ("instantiation", "realization")]:
                scan_out = os.path.join(d, f"{task_arg}.jsonl")
                sel_out = os.path.join(d, f"{task_arg}.tsv")
                rc = ORE.main(["scan", zpath, scan_out, "--task", task_arg, "--jobs", "1"])
                self.assertEqual(rc, 0)
                rows = [json.loads(ln) for ln in Path(scan_out).read_text().splitlines()]
                self.assertEqual({r["file"] for r in rows}, {"o1.owl", "o2.owl"})
                self.assertTrue(all(r["task"] == canonical for r in rows))
                rc2 = ORE.main(["select", scan_out, sel_out])
                self.assertEqual(rc2, 0)
                lines = Path(sel_out).read_text().splitlines()
                self.assertEqual(len(lines), 3)  # header + 2 dl files


class KoncludeTaskTests(unittest.TestCase):
    def test_convert_realization_owl_xml_and_xml_base(self):
        owx = f"""<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" xml:base="{EX}">
  <Prefix name="ex" IRI="{EX}"/>
  <Declaration><NamedIndividual IRI="#i1"/></Declaration>
  <Declaration><NamedIndividual abbreviatedIRI="ex:i2"/></Declaration>
  <ClassAssertion><Class IRI="#A"/><NamedIndividual IRI="#i1"/></ClassAssertion>
  <ClassAssertion><Class abbreviatedIRI="ex:B"/><NamedIndividual IRI="#i1"/></ClassAssertion>
  <ClassAssertion><Class IRI="{THING}"/><NamedIndividual abbreviatedIRI="ex:i2"/></ClassAssertion>
</Ontology>
"""
        src = f"""Prefix(:=<{EX}>)
Ontology(
  Declaration(NamedIndividual(:i1))
  Declaration(NamedIndividual(:i2))
  Declaration(NamedIndividual(:orphan))
)
"""
        with tempfile.TemporaryDirectory() as d:
            raw = Path(d) / "raw.owx"
            inp = Path(d) / "in.ofn"
            out = Path(d) / "out.ofn"
            raw.write_text(owx)
            inp.write_text(src)
            consistent, n_inds, n_ass = KONCLUDE.convert_realization(str(raw), str(out), str(inp))
            self.assertTrue(consistent)
            self.assertEqual(n_inds, 3)
            self.assertEqual(n_ass, 5)  # i1: A, B, Thing; i2: Thing; orphan: Thing
            lines = out.read_text().splitlines()
            self.assertIn(f"Declaration(NamedIndividual(<{EX}orphan>))", lines)
            self.assertIn(f"ClassAssertion(<{EX}A> <{EX}i1>)", lines)
            self.assertIn(f"ClassAssertion(<{EX}B> <{EX}i1>)", lines)
            self.assertIn(f"ClassAssertion(<{THING}> <{EX}orphan>)", lines)

    def test_convert_realization_inconsistent_with_and_without_individuals(self):
        owx_with_ind = f"""<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#">
  <Declaration><Class IRI="{NOTHING}"/></Declaration>
  <Declaration><NamedIndividual IRI="{EX}i1"/></Declaration>
  <ClassAssertion><Class IRI="{NOTHING}"/><NamedIndividual IRI="{EX}i1"/></ClassAssertion>
</Ontology>
"""
        owx_no_ind = f"""<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#">
  <Declaration><Class IRI="{NOTHING}"/></Declaration>
</Ontology>
"""
        with tempfile.TemporaryDirectory() as d:
            for idx, body in enumerate((owx_with_ind, owx_no_ind)):
                raw = Path(d) / f"r{idx}.owx"
                out = Path(d) / f"o{idx}.ofn"
                raw.write_text(body)
                consistent, n_inds, n_ass = KONCLUDE.convert_realization(str(raw), str(out))
                self.assertFalse(consistent)
                self.assertEqual(n_ass, 0)
                lines = out.read_text().splitlines()
                self.assertIn(f"SubClassOf(<{THING}> <{NOTHING}>)", lines)
                if idx == 0:
                    self.assertEqual(n_inds, 1)
                    self.assertIn(f"Declaration(NamedIndividual(<{EX}i1>))", lines)
                else:
                    self.assertEqual(n_inds, 0)

    def test_parse_consistency_file_and_log(self):
        with tempfile.TemporaryDirectory() as d:
            p_true = Path(d) / "t.txt"
            p_true.write_text("true\n")
            p_false = Path(d) / "f.txt"
            p_false.write_text("false\n")
            self.assertTrue(KONCLUDE.parse_consistency(str(p_true)))
            self.assertFalse(KONCLUDE.parse_consistency(str(p_false)))
            self.assertTrue(KONCLUDE.parse_consistency(None, "Ontology 'x' is consistent."))
            self.assertFalse(KONCLUDE.parse_consistency(None, "Ontology 'x' is inconsistent."))
            with self.assertRaises(ValueError):
                KONCLUDE.parse_consistency(None, "no verdict")

    def test_konclude_run_wrapper_for_consistency_and_realization(self):
        with tempfile.TemporaryDirectory() as d:
            fake = Path(d) / "fake_konclude.py"
            fake.write_text(f"""#!{sys.executable}
import sys
cmd = sys.argv[1]
out = sys.argv[sys.argv.index("-o") + 1]
print("Ontology parsed in 2 ms.")
if cmd == "consistency":
    open(out, "w").write("true\\n")
    print("Ontology 'test' is consistent.")
elif cmd == "realization":
    open(out, "w").write('''<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#">
  <Declaration><NamedIndividual IRI="{EX}i1"/></Declaration>
  <ClassAssertion><Class IRI="{EX}A"/><NamedIndividual IRI="{EX}i1"/></ClassAssertion>
</Ontology>''')
print("Total processing time: 11 ms.")
""")
            os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR)
            inp = Path(d) / "in.ofn"
            inp.write_text(f"Prefix(:=<{EX}>)\nOntology(\nClassAssertion(:A :i1)\n)\n")

            cons_out = Path(d) / "cons.txt"
            p1 = subprocess.run(
                [sys.executable, str(ELK_DIR / "konclude.py"), "run", "--konclude", str(fake),
                 "--task", "consistency", "--threads", "1", "--output", str(cons_out), str(inp)],
                check=True, capture_output=True, text=True,
            )
            j1 = json.loads(p1.stdout)
            self.assertEqual(j1["task"], "consistency")
            self.assertTrue(j1["consistent"])
            self.assertEqual(j1["consistencyMs"], [9.0])
            self.assertEqual(cons_out.read_text().strip(), "consistent")

            real_out = Path(d) / "real.ofn"
            p2 = subprocess.run(
                [sys.executable, str(ELK_DIR / "konclude.py"), "run", "--konclude", str(fake),
                 "--task", "realization", "--threads", "1", "--realization", str(real_out), str(inp)],
                check=True, capture_output=True, text=True,
            )
            j2 = json.loads(p2.stdout)
            self.assertEqual(j2["task"], "realization")
            self.assertTrue(j2["consistent"])
            self.assertEqual(j2["individuals"], 1)
            self.assertEqual(j2["classAssertions"], 2)
            self.assertEqual(j2["realizeMs"], [9.0])
            self.assertIn(f"ClassAssertion(<{EX}A> <{EX}i1>)", real_out.read_text().splitlines())


class OracleComparisonTests(unittest.TestCase):
    def test_dl_oracle_consistency_matrix(self):
        with tempfile.TemporaryDirectory() as d:
            c_txt = Path(d) / "c.txt"
            c_txt.write_text("consistent\n")
            c_json = Path(d) / "c.json"
            c_json.write_text(json.dumps({"consistent": True, "consistency": "consistent"}))
            i_ofn = Path(d) / "i.ofn"
            i_ofn.write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\n")
            i_ours = Path(d) / "i.real"
            i_ours.write_text(f"INCONSISTENT\nIND {EX}i1\n")
            u_json = Path(d) / "u.json"
            u_json.write_text(json.dumps({"consistency": "unknown"}))

            self.assertTrue(DL_ORACLE.compare_consistency(str(c_txt), str(c_json))["agree"])
            self.assertTrue(DL_ORACLE.compare_consistency(str(i_ofn), str(i_ours))["agree"])
            self.assertFalse(DL_ORACLE.compare_consistency(str(c_txt), str(i_ofn))["agree"])
            self.assertFalse(DL_ORACLE.compare_consistency(str(c_txt), str(u_json))["agree"])

    def test_dl_oracle_realization_equivalence_and_differences(self):
        with tempfile.TemporaryDirectory() as d:
            ref = Path(d) / "ref.ofn"
            ref.write_text("\n".join([
                f"Declaration(NamedIndividual(<{EX}i1>))",
                f"Declaration(NamedIndividual(<{EX}i2>))",
                f"ClassAssertion(<{EX}A> <{EX}i1>)",
                f"ClassAssertion(<{EX}B> <{EX}i1>)",
                f"ClassAssertion(<{THING}> <{EX}i1>)",
                f"ClassAssertion(<{THING}> <{EX}i2>)",
            ]) + "\n")
            ours_ok = Path(d) / "ours_ok.real"
            ours_ok.write_text("\n".join([
                f"IND {EX}i1",
                f"IND {EX}i2",
                f"TYPE {EX}i1 {EX}A",
                f"TYPE {EX}i1 {EX}B",
                # owl:Thing is implied even if omitted
            ]) + "\n")
            res = DL_ORACLE.compare_realization(str(ref), str(ours_ok), strict=True)
            self.assertTrue(res["agree"], res)
            self.assertEqual(res["individuals"], 2)
            self.assertEqual(res["missingAssertions"], 0)
            self.assertEqual(res["extraAssertions"], 0)

            ours_diff = Path(d) / "ours_diff.real"
            ours_diff.write_text("\n".join([
                f"IND {EX}i1",
                f"TYPE {EX}i1 {EX}A",
                f"TYPE {EX}i1 {EX}Extra",
            ]) + "\n")
            r_non_strict = DL_ORACLE.compare_realization(str(ref), str(ours_diff), strict=False)
            self.assertFalse(r_non_strict["agree"])
            self.assertEqual(r_non_strict["missingAssertions"], 1)
            self.assertEqual(r_non_strict["extraAssertions"], 1)
            self.assertEqual(r_non_strict["onlyReference"], 1)

            ours_missing_ind = Path(d) / "ours_missing_ind.real"
            ours_missing_ind.write_text(f"IND {EX}i1\nTYPE {EX}i1 {EX}A\nTYPE {EX}i1 {EX}B\n")
            self.assertTrue(DL_ORACLE.compare_realization(str(ref), str(ours_missing_ind), strict=False)["agree"])
            self.assertFalse(DL_ORACLE.compare_realization(str(ref), str(ours_missing_ind), strict=True)["agree"])

            ref_inc = Path(d) / "ref_inc.ofn"
            ref_inc.write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i1>))\n")
            ours_inc = Path(d) / "ours_inc.real"
            ours_inc.write_text(f"INCONSISTENT\nIND {EX}i1\n")
            self.assertTrue(DL_ORACLE.compare_realization(str(ref_inc), str(ours_inc), strict=True)["agree"])
            self.assertFalse(DL_ORACLE.compare_realization(str(ref), str(ours_inc), strict=False)["agree"])

    def _run_ours_compare(self, extra_args):
        p = subprocess.run(
            [sys.executable, str(ELK_DIR / "ours-compare.py"), *extra_args],
            check=True, capture_output=True, text=True,
        )
        return json.loads(p.stdout)

    def test_ours_compare_consistency_outcomes(self):
        with tempfile.TemporaryDirectory() as d:
            ref_c = Path(d) / "ref_c.txt"
            ref_c.write_text("consistent\n")
            ref_i = Path(d) / "ref_i.txt"
            ref_i.write_text("inconsistent\n")
            rep = Path(d) / "rep.json"

            def judge(ref_path, report_obj):
                rep.write_text(json.dumps(report_obj))
                return self._run_ours_compare([
                    "--task", "consistency", "--status", "0", "--name", "o1",
                    "--hermit", str(ref_path), "--report", str(rep),
                ])["outcome"]

            base = {"complete": True, "outside": 0, "rules": 0, "partial": {}, "tier": "horn"}
            self.assertEqual(judge(ref_c, {**base, "consistency": "consistent"}), "equal")
            self.assertEqual(judge(ref_i, {**base, "consistency": "inconsistent"}), "equal")
            self.assertEqual(judge(ref_c, {**base, "consistency": "inconsistent"}), "unsound")
            self.assertEqual(judge(ref_i, {**base, "consistency": "consistent"}), "differs")
            self.assertEqual(judge(ref_c, {**base, "consistency": "unknown"}), "differs")
            self.assertEqual(judge(ref_i, {**base, "complete": False, "outside": 2, "consistency": "unknown"}), "sound")
            self.assertEqual(judge(ref_i, {**base, "complete": False, "outside": 2, "consistency": "inconsistent"}), "sound")
            self.assertEqual(judge(ref_i, {**base, "complete": False, "outside": 2, "consistency": "consistent"}), "unsound")

    def test_ours_compare_realization_outcomes(self):
        with tempfile.TemporaryDirectory() as d:
            ref_c = Path(d) / "ref_c.ofn"
            ref_c.write_text(f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\nClassAssertion(<{EX}B> <{EX}i1>)\n")
            ref_i = Path(d) / "ref_i.ofn"
            ref_i.write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i1>))\n")
            ours = Path(d) / "ours.real"
            rep = Path(d) / "rep.json"

            def judge(ref_path, ours_text, report_obj):
                ours.write_text(ours_text)
                rep.write_text(json.dumps(report_obj))
                return self._run_ours_compare([
                    "--task", "realization", "--status", "0", "--name", "o1",
                    "--konclude", str(ref_path), "--report", str(rep), "--realization", str(ours),
                ])["outcome"]

            base = {"complete": True, "outside": 0, "rules": 0, "partial": {}, "tier": "disjunctive", "consistency": "consistent"}
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\nTYPE {EX}i1 {EX}B\n", base), "equal")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n", base), "differs")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n", {**base, "complete": False, "outside": 1}), "sound")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\nTYPE {EX}i1 {EX}Bogus\n", base), "unsound")
            self.assertEqual(judge(ref_c, f"INCONSISTENT\nIND {EX}i1\n", {**base, "consistency": "inconsistent"}), "unsound")
            self.assertEqual(judge(ref_i, f"INCONSISTENT\nIND {EX}i1\n", {**base, "consistency": "inconsistent"}), "equal")
            self.assertEqual(judge(ref_i, f"IND {EX}i1\n", {**base, "complete": False, "outside": 1, "consistency": "unknown"}), "sound")
            self.assertEqual(judge(ref_i, f"IND {EX}i1\n", {**base, "complete": False, "outside": 1, "consistency": "consistent"}), "unsound")


class BenchmarkAggregationAndFormattingTests(unittest.TestCase):
    def test_judge_analyze_and_format_realization_and_consistency(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            (out / "hermit").mkdir(parents=True)
            for rnd in (1, 2):
                (out / f"r{rnd}" / "sparkles").mkdir(parents=True)
                (out / f"r{rnd}" / "konclude").mkdir(parents=True)

            # Strata file
            strata = Path(d) / "strata.tsv"
            strata.write_text(
                "file\tset\tstratum\tband\ttracks\tlogical\tclasses\tnonel_axioms\tnonel_classes\tnonhorn_axioms\texpressivity\tbytes\ttwin_of\n"
                "o1.owl\tdev\thorn\ts\tdl\t10\t3\t1\t1\t0\tHorn\t100\t\n"
                "o2.owl\tdev\tdl-oiq\ts\tdl\t12\t4\t2\t2\t1\tSROIQ\t120\t\n"
            )
            # Round 1 realization outputs + HermiT refs
            (out / "hermit" / "o1.ofn").write_text(f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\n")
            (out / "hermit" / "o2.ofn").write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i2>))\n")
            (out / "r1" / "konclude" / "o1.t1.ofn").write_text(f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\n")
            (out / "r1" / "konclude" / "o2.t1.ofn").write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i2>))\n")
            (out / "r1" / "sparkles" / "o1.t1.real").write_text(f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n")
            (out / "r1" / "sparkles" / "o2.t1.real").write_text(f"INCONSISTENT\nIND {EX}i2\n")

            log_lines = []
            for rnd, (s1, k1, s2, k2) in [(1, (4.0, 20.0, 10.0, 5.0)), (2, (6.0, 24.0, 12.0, 6.0))]:
                for name, sms, kms, cons in [("o1", s1, k1, "consistent"), ("o2", s2, k2, "inconsistent")]:
                    (out / f"r{rnd}" / "sparkles" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "complete": True, "outside": 0, "rules": 0,
                        "partial": {}, "tier": "horn" if name == "o1" else "disjunctive",
                        "consistency": cons, "consistent": cons == "consistent",
                        "readMs": 1.0, "classifyMs": [sms * 0.8], "classifyMedianMs": sms * 0.8,
                        "realizeMs": [sms * 0.2], "realizeMedianMs": sms * 0.2,
                        "totalReasonMs": [sms], "totalReasonMedianMs": sms,
                        "individuals": 1, "classAssertions": 2 if name == "o1" else 0,
                    }))
                    (out / f"r{rnd}" / "sparkles" / f"{name}.t1.err").write_text("")
                    (out / f"r{rnd}" / "konclude" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "consistent": cons == "consistent",
                        "realizeMs": [kms], "wallMs": [kms + 5.0],
                    }))
                    (out / f"r{rnd}" / "konclude" / f"{name}.t1.err").write_text("")
                    log_lines.append(f"r{rnd} sparkles {name} t1 status=0 wallMs={sms + 1.0}")
                    log_lines.append(f"r{rnd} konclude {name} t1 status=0 wallMs={kms + 5.0}")
            (out / "log.txt").write_text("\n".join(log_lines) + "\n")

            judged = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(len(judged), 2)
            for j in judged:
                self.assertEqual(j["reference"], "hermit")
                self.assertEqual(j["sparkles"]["outcome"], "equal")
                self.assertEqual(j["konclude"]["outcome"], "equal")

            rows = BENCH.analyze_run(str(out), "realization", strata_path=str(strata))
            by_name = {r["name"]: r for r in rows}
            self.assertEqual(by_name["o1"]["stratum"], "horn")
            self.assertAlmostEqual(by_name["o1"]["sparklesMedianMs"], 5.0)
            self.assertAlmostEqual(by_name["o1"]["koncludeMedianMs"], 22.0)
            self.assertTrue(by_name["o1"]["fasterEveryRound"])
            self.assertFalse(by_name["o1"]["slowerEveryRound"])
            self.assertEqual(by_name["o2"]["stratum"], "dl-oiq")
            self.assertTrue(by_name["o2"]["slowerEveryRound"])
            self.assertFalse(by_name["o2"]["fasterEveryRound"])

            md = BENCH.format_markdown(rows, "realization")
            self.assertIn("### ORE 2015 DL realization summary", md)
            self.assertIn("| `horn` | 1 | 1 | 1 | 1 | 0 | 0 | 0 |", md)
            self.assertIn("| `dl-oiq` | 1 | 1 | 1 | 1 | 0 | 0 | 0 |", md)
            self.assertIn("| **all** | 1 | 2 | 2 | 2 | 0 | 0 | 0 |", md)
            self.assertIn("| `o1` | `horn` | 1 |", md)
            self.assertIn("| `o2` | `dl-oiq` | 1 |", md)

    def test_cmd_run_interleaves_rounds_and_runs_hermit_reference(self):
        with tempfile.TemporaryDirectory() as d:
            files_dir = Path(d) / "files"
            files_dir.mkdir()
            (files_dir / "o1.owl").write_text(f"Prefix(:=<{EX}>)\nOntology(\nClassAssertion(:A :i1)\n)\n")

            fake_sparkles = Path(d) / "fake_sparkles.py"
            fake_sparkles.write_text(f"""#!{sys.executable}
import json, sys
real = sys.argv[sys.argv.index("--realization") + 1] if "--realization" in sys.argv else None
if real:
    open(real, "w").write("IND {EX}i1\\nTYPE {EX}i1 {EX}A\\n")
print(json.dumps({{
    "task": "realization", "complete": True, "outside": 0, "rules": 0,
    "partial": {{}}, "tier": "el", "consistency": "consistent", "consistent": True,
    "readMs": 1.0, "classifyMs": [2.0], "classifyMedianMs": 2.0,
    "realizeMs": [0.5], "realizeMedianMs": 0.5,
    "totalReasonMs": [2.5], "totalReasonMedianMs": 2.5,
    "individuals": 1, "classAssertions": 2,
}}))
""")
            fake_konclude = Path(d) / "fake_konclude.py"
            fake_konclude.write_text(f"""#!{sys.executable}
import sys
out = sys.argv[sys.argv.index("-o") + 1]
print("Ontology parsed in 1 ms.")
open(out, "w").write('''<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#">
  <Declaration><NamedIndividual IRI="{EX}i1"/></Declaration>
  <ClassAssertion><Class IRI="{EX}A"/><NamedIndividual IRI="{EX}i1"/></ClassAssertion>
</Ontology>''')
print("Total processing time: 9 ms.")
""")
            fake_hermit = Path(d) / "fake_hermit.py"
            fake_hermit.write_text(f"""#!{sys.executable}
import json, sys
real = sys.argv[sys.argv.index("--realization") + 1]
open(real, "w").write(
    "Declaration(NamedIndividual(<{EX}i1>))\\n"
    "ClassAssertion(<{EX}A> <{EX}i1>)\\n"
    "ClassAssertion(<{THING}> <{EX}i1>)\\n"
)
print(json.dumps({{"task": "realization", "consistent": True, "individuals": 1, "classAssertions": 2}}))
""")
            for p in (fake_sparkles, fake_konclude, fake_hermit):
                os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)

            out_dir = Path(d) / "out"
            rc = BENCH.main([
                "run", "--task", "realization",
                "--sparkles", str(fake_sparkles),
                "--konclude", str(fake_konclude),
                "--hermit", str(fake_hermit),
                "--files-dir", str(files_dir),
                "--out", str(out_dir),
                "--threads", "1",
                "--rounds", "2",
                "--repeat", "1",
                "--timeout", "0",
                "--no-scope",
                "o1.owl",
            ])
            self.assertEqual(rc, 0)
            log_lines = (out_dir / "log.txt").read_text().splitlines()
            # Round 1: hermit, then sparkles, then konclude; Round 2: konclude, then sparkles
            tools_in_order = [ln.split()[1] for ln in log_lines if ln.startswith("r")]
            self.assertEqual(tools_in_order, ["hermit", "sparkles", "konclude", "konclude", "sparkles"])
            self.assertEqual(log_lines[-1], "TIME-DONE")
            # Round 2 temporary raw file should be cleaned up
            self.assertFalse((out_dir / "r2" / "konclude" / "o1.t1.konclude.owx").exists())

            judged = BENCH.judge_run(str(out_dir), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged[0]["konclude"]["outcome"], "equal")
            rows = BENCH.analyze_run(str(out_dir), "realization")
            self.assertEqual(len(rows), 1)
            self.assertAlmostEqual(rows[0]["sparklesMedianMs"], 2.5)
            self.assertAlmostEqual(rows[0]["koncludeMedianMs"], 8.0)
            self.assertTrue(rows[0]["fasterEveryRound"])


if __name__ == "__main__":
    unittest.main()

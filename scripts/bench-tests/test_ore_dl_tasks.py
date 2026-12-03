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
        r = ap.parse_args([
            "realization", "--strict",
            "--ref-report", "ref.json",
            "--other-report", "other.json",
            "ref.ofn", "ours.real",
        ])
        self.assertEqual(r.task, "realization")
        self.assertTrue(r.strict)
        self.assertEqual(r.ref_report, "ref.json")
        self.assertEqual(r.other_report, "other.json")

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
        sc_cons = BENCH.sparkles_command("/bin/el_classify", "consistency", 1, 1, "in.owl", out_file="c.cons")
        self.assertEqual(sc_cons, ["/bin/el_classify", "--threads", "1", "--repeat", "1",
                                   "--task", "consistency", "--output", "c.cons", "in.owl"])
        kc = BENCH.konclude_command("/bin/Konclude", "consistency", 1, "in.owl", out_file="c.cons")
        self.assertIn("--task", kc)
        self.assertIn("consistency", kc)
        self.assertIn("--output", kc)
        kr = BENCH.konclude_raw_command("/bin/Konclude", "realization", 4, "in.owl", "raw.owx")
        self.assertEqual(kr, ["/bin/Konclude", "realization", "-w", "4", "-v", "-i", "in.owl", "-o", "raw.owx"])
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

    def test_shared_inventory_preserves_classification_split_across_task_membership(self):
        header = "ore2015_filename,expressivity,owl2_el,owl2_ql,owl2_rl,logical_axiom_count,filesize\n"
        with tempfile.TemporaryDirectory() as d:
            zpath = os.path.join(d, "ore_membership.zip")
            with zipfile.ZipFile(zpath, "w") as z:
                for fname, cls_name in [
                    ("one.owl", "A1"),
                    ("two.owl", "A2"),
                    ("three.owl", "A3"),
                    ("four.owl", "A4"),
                ]:
                    z.writestr(
                        f"pool_sample/files/{fname}",
                        f"Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:{cls_name} ObjectUnionOf(:B :C))\n)\n",
                    )
                cls_rows = [
                    "one.owl,ALC,false,false,false,1,80",
                    "two.owl,ALC,false,false,false,1,80",
                    "three.owl,ALC,false,false,false,1,80",
                ]
                cons_rows = [
                    "two.owl,ALC,false,false,false,1,80",
                    "three.owl,ALC,false,false,false,1,80",
                    "four.owl,ALC,false,false,false,1,80",
                ]
                # Realization omits one.owl (which previously shifted two.owl across the held-out boundary)
                inst_rows = [
                    "two.owl,ALC,false,false,false,1,80",
                    "four.owl,ALC,false,false,false,1,80",
                ]
                for track, rows_map in [
                    ("dl", {"classification": cls_rows, "consistency": cons_rows, "instantiation": inst_rows}),
                    ("pure_dl", {"classification": [], "consistency": [], "instantiation": []}),
                    ("el", {"classification": [], "consistency": [], "instantiation": []}),
                ]:
                    for tdir, rlist in rows_map.items():
                        body = header + ("\n".join(rlist) + "\n" if rlist else "")
                        z.writestr(f"pool_sample/{track}/{tdir}/metadata.csv", body)

            splits = {}
            for task in ("classification", "consistency", "realization"):
                scan_out = os.path.join(d, f"{task}.jsonl")
                sel_out = os.path.join(d, f"{task}.tsv")
                self.assertEqual(ORE.main(["scan", zpath, scan_out, "--task", task, "--jobs", "1"]), 0)
                self.assertEqual(ORE.main(["select", scan_out, sel_out]), 0)
                splits[task] = {
                    row["file"]: row["set"]
                    for row in (
                        dict(zip(
                            Path(sel_out).read_text().splitlines()[0].split("\t"),
                            ln.split("\t"),
                        ))
                        for ln in Path(sel_out).read_text().splitlines()[1:]
                    )
                }

            # Classification split assigns all 3 groups to distinct sets (dev, heldout, final)
            self.assertEqual(set(splits["classification"].values()), {"dev", "heldout", "final"})
            # Shared ontologies MUST keep the exact same split across all tasks
            self.assertEqual(splits["realization"]["two.owl"], splits["classification"]["two.owl"])
            self.assertEqual(splits["consistency"]["two.owl"], splits["classification"]["two.owl"])
            self.assertEqual(splits["consistency"]["three.owl"], splits["classification"]["three.owl"])
            # Extra ontology absent from classification keeps one deterministic split across tasks
            self.assertEqual(splits["realization"]["four.owl"], splits["consistency"]["four.owl"])

    def test_shared_inventory_preserves_split_for_twins_under_different_names(self):
        header = "ore2015_filename,expressivity,owl2_el,owl2_ql,owl2_rl,logical_axiom_count,filesize\n"
        twin_body = "Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:Twin ObjectUnionOf(:B :C))\n)\n"
        other_body = "Prefix(:=<http://ex/>)\nOntology(\nSubClassOf(:Other ObjectUnionOf(:D :E))\n)\n"
        with tempfile.TemporaryDirectory() as d:
            zpath = os.path.join(d, "ore_twins.zip")
            with zipfile.ZipFile(zpath, "w") as z:
                z.writestr("pool_sample/files/0_real_twin.owl", twin_body)
                z.writestr("pool_sample/files/a_twin.owl", twin_body)
                z.writestr("pool_sample/files/z_twin.owl", twin_body)
                z.writestr("pool_sample/files/other.owl", other_body)
                cls_rows = [
                    "a_twin.owl,ALC,false,false,false,1,80",
                    "z_twin.owl,ALC,false,false,false,1,80",
                    "other.owl,ALC,false,false,false,1,80",
                ]
                # Realization drops classification's first twin a_twin.owl and adds an
                # earlier-sorting twin 0_real_twin.owl
                inst_rows = [
                    "0_real_twin.owl,ALC,false,false,false,1,80",
                    "z_twin.owl,ALC,false,false,false,1,80",
                    "other.owl,ALC,false,false,false,1,80",
                ]
                for track, rows_map in [
                    ("dl", {"classification": cls_rows, "consistency": cls_rows, "instantiation": inst_rows}),
                    ("pure_dl", {"classification": [], "consistency": [], "instantiation": []}),
                    ("el", {"classification": [], "consistency": [], "instantiation": []}),
                ]:
                    for tdir, rlist in rows_map.items():
                        body = header + ("\n".join(rlist) + "\n" if rlist else "")
                        z.writestr(f"pool_sample/{track}/{tdir}/metadata.csv", body)

            cls_scan = os.path.join(d, "cls.jsonl")
            cls_tsv = os.path.join(d, "cls.tsv")
            real_scan = os.path.join(d, "real.jsonl")
            real_tsv = os.path.join(d, "real.tsv")
            self.assertEqual(ORE.main(["scan", zpath, cls_scan, "--task", "classification", "--jobs", "1"]), 0)
            self.assertEqual(ORE.main(["scan", zpath, real_scan, "--task", "realization", "--jobs", "1"]), 0)
            self.assertEqual(ORE.main(["select", cls_scan, cls_tsv]), 0)
            self.assertEqual(ORE.main(["select", real_scan, real_tsv]), 0)

            def read_sets(p):
                lns = Path(p).read_text().splitlines()
                hdr = lns[0].split("\t")
                return {dict(zip(hdr, ln.split("\t")))["file"]: dict(zip(hdr, ln.split("\t")))["set"] for ln in lns[1:]}

            cls_sets = read_sets(cls_tsv)
            real_sets = read_sets(real_tsv)
            self.assertEqual(cls_sets["a_twin.owl"], cls_sets["z_twin.owl"])
            self.assertEqual(real_sets["0_real_twin.owl"], cls_sets["a_twin.owl"])
            self.assertEqual(real_sets["z_twin.owl"], cls_sets["a_twin.owl"])
            self.assertEqual(real_sets["other.owl"], cls_sets["other.owl"])

            # Also verify legacy scans without embedded split fields can project via --inventory
            stripped_cls = os.path.join(d, "stripped_cls.jsonl")
            stripped_real = os.path.join(d, "stripped_real.jsonl")
            for src, dst in [(cls_scan, stripped_cls), (real_scan, stripped_real)]:
                out_rows = []
                for ln in Path(src).read_text().splitlines():
                    obj = json.loads(ln)
                    for k in ("set", "split_rep", "split_stratum", "split_band", "split_rank"):
                        obj.pop(k, None)
                    out_rows.append(json.dumps(obj))
                Path(dst).write_text("\n".join(out_rows) + "\n")
            projected_tsv = os.path.join(d, "projected_real.tsv")
            self.assertEqual(
                ORE.main(["select", stripped_real, projected_tsv, "--inventory", stripped_cls]),
                0,
            )
            self.assertEqual(read_sets(projected_tsv), real_sets)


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

    def test_relative_owl_xml_prefix_resolves_against_xml_base_and_rejects_unresolved(self):
        owx = """<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" xml:base="https://example.org/sub/">
  <Prefix name="ex" IRI="../vocab/"/>
  <Declaration><Class abbreviatedIRI="ex:C"/></Declaration>
  <Declaration><NamedIndividual IRI="#i"/></Declaration>
  <ClassAssertion><Class abbreviatedIRI="ex:C"/><NamedIndividual IRI="#i"/></ClassAssertion>
</Ontology>
"""
        cls_owx = """<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" xml:base="https://example.org/sub/">
  <Prefix name="ex" IRI="../vocab/"/>
  <SubClassOf><Class abbreviatedIRI="ex:Sub"/><Class abbreviatedIRI="ex:Sup"/></SubClassOf>
</Ontology>
"""
        unresolved_owx = """<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" xml:base="https://example.org/sub/">
  <ClassAssertion><Class abbreviatedIRI="missing:C"/><NamedIndividual IRI="#i"/></ClassAssertion>
</Ontology>
"""
        unresolved_cls_owx = """<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" xml:base="https://example.org/sub/">
  <SubClassOf><Class abbreviatedIRI="missing:Sub"/><Class IRI="#Sup"/></SubClassOf>
</Ontology>
"""
        with tempfile.TemporaryDirectory() as d:
            raw = Path(d) / "rel.owx"
            out = Path(d) / "rel.ofn"
            raw.write_text(owx)
            consistent, n_inds, n_ass = KONCLUDE.convert_realization(str(raw), str(out))
            self.assertTrue(consistent)
            self.assertEqual(n_inds, 1)
            self.assertEqual(n_ass, 2)
            lines = out.read_text().splitlines()
            self.assertIn("ClassAssertion(<https://example.org/vocab/C> <https://example.org/sub/#i>)", lines)
            self.assertIn("Declaration(NamedIndividual(<https://example.org/sub/#i>))", lines)

            raw_cls = Path(d) / "rel_cls.owx"
            out_cls = Path(d) / "rel_cls.ofn"
            raw_cls.write_text(cls_owx)
            KONCLUDE.convert(str(raw_cls), str(out_cls))
            self.assertIn(
                "SubClassOf(<https://example.org/vocab/Sub> <https://example.org/vocab/Sup>)",
                out_cls.read_text().splitlines(),
            )

            raw_bad = Path(d) / "unresolved.owx"
            raw_bad.write_text(unresolved_owx)
            with self.assertRaises(ValueError):
                KONCLUDE.convert_realization(str(raw_bad), str(Path(d) / "bad.ofn"))
            raw_bad_cls = Path(d) / "unresolved_cls.owx"
            raw_bad_cls.write_text(unresolved_cls_owx)
            with self.assertRaises(ValueError):
                KONCLUDE.read_owx(str(raw_bad_cls))

    def test_konclude_run_rejects_all_parsers_failed_and_accepts_fallback(self):
        with tempfile.TemporaryDirectory() as d:
            # Simulates Konclude 0.7.0-1138 exiting 0 after "All parsers failed"
            fake_fail = Path(d) / "fake_konclude_fail.py"
            fake_fail.write_text(f"""#!{sys.executable}
import sys
cmd = sys.argv[1]
out = sys.argv[sys.argv.index("-o") + 1]
print("{{error}} 10:00:00:001 >> XML parsing error at 1:1: 'Start tag expected.'.")
print("{{error}} 10:00:00:002 >> All parsers failed for 'bad.owl'.")
print("{{info}} 10:00:00:002 >> Ontology parsed in 0 ms.")
if cmd == "consistency":
    open(out, "w").write("true\\n")
    print("{{info}} 10:00:00:003 >> Ontology 'bad.owl' is consistent.")
else:
    open(out, "w").write('<?xml version="1.0"?><Ontology xmlns="http://www.w3.org/2002/07/owl#"/>')
print("{{info}} 10:00:00:004 >> Total processing time: 4 ms.")
""")
            # Simulates successful fallback after XML parser attempt fails on OFN-in-.owl
            fake_fallback = Path(d) / "fake_konclude_fallback.py"
            fake_fallback.write_text(f"""#!{sys.executable}
import sys
out = sys.argv[sys.argv.index("-o") + 1]
print("{{error}} 10:00:00:001 >> XML parsing error at 1:1: 'Start tag expected.'.")
print("{{info}} 10:00:00:002 >> Ontology parsed in 1 ms.")
open(out, "w").write("true\\n")
print("{{info}} 10:00:00:003 >> Ontology 'fallback.owl' is consistent.")
print("{{info}} 10:00:00:004 >> Total processing time: 5 ms.")
""")
            for p in (fake_fail, fake_fallback):
                os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)
            bad_inp = Path(d) / "bad.owl"
            bad_inp.write_text("not an ontology\n")

            for task, flag, out_name in [
                ("consistency", "--output", "bad.cons"),
                ("realization", "--realization", "bad.ofn"),
            ]:
                out_file = Path(d) / out_name
                p = subprocess.run(
                    [sys.executable, str(ELK_DIR / "konclude.py"), "run", "--konclude", str(fake_fail),
                     "--task", task, "--threads", "1", flag, str(out_file), str(bad_inp)],
                    capture_output=True, text=True,
                )
                self.assertNotEqual(p.returncode, 0, f"{task}: expected failure on All parsers failed")
                self.assertEqual(p.stdout.strip(), "")
                self.assertFalse(out_file.exists())

            ok_out = Path(d) / "fallback.cons"
            p_ok = subprocess.run(
                [sys.executable, str(ELK_DIR / "konclude.py"), "run", "--konclude", str(fake_fallback),
                 "--task", "consistency", "--threads", "1", "--output", str(ok_out), str(bad_inp)],
                capture_output=True, text=True,
            )
            self.assertEqual(p_ok.returncode, 0, p_ok.stderr)
            self.assertTrue(json.loads(p_ok.stdout)["consistent"])
            self.assertEqual(ok_out.read_text().strip(), "consistent")

            # Unrecognized raw verdict must fail instead of falling through to log text
            bad_raw = Path(d) / "maybe.txt"
            bad_raw.write_text("maybe\n")
            with self.assertRaises(ValueError):
                KONCLUDE.parse_consistency(str(bad_raw), "Ontology 'x' is consistent.")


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

            base = {
                "complete": True, "outside": 0, "rules": 0, "partial": {},
                "tier": "disjunctive", "consistency": "consistent", "consistent": True,
            }
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\nTYPE {EX}i1 {EX}B\n", base), "equal")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n", base), "differs")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n", {**base, "complete": False, "outside": 1}), "sound")
            self.assertEqual(judge(ref_c, f"IND {EX}i1\nTYPE {EX}i1 {EX}A\nTYPE {EX}i1 {EX}Bogus\n", base), "unsound")
            self.assertEqual(judge(ref_c, f"INCONSISTENT\nIND {EX}i1\n", {**base, "consistency": "inconsistent"}), "unsound")
            self.assertEqual(judge(ref_i, f"INCONSISTENT\nIND {EX}i1\n", {**base, "consistency": "inconsistent"}), "equal")
            self.assertEqual(judge(ref_i, f"IND {EX}i1\n", {**base, "complete": False, "outside": 1, "consistency": "unknown"}), "sound")
            self.assertEqual(judge(ref_i, f"IND {EX}i1\n", {**base, "complete": False, "outside": 1, "consistency": "consistent"}), "unsound")

    def test_realization_judge_signature_enforcement_and_unrecognized_oracle_content(self):
        with tempfile.TemporaryDirectory() as d:
            rep = Path(d) / "rep.json"
            base = {
                "complete": True, "outside": 0, "rules": 0, "partial": {},
                "tier": "disjunctive", "consistency": "consistent", "consistent": True,
            }
            rep.write_text(json.dumps(base))

            # 1) Dropped named individual: ref has C(i), D(j); ours has only C(i)
            ref_ij = Path(d) / "ref_ij.ofn"
            ref_ij.write_text(
                f"Declaration(NamedIndividual(<{EX}i>))\n"
                f"Declaration(NamedIndividual(<{EX}j>))\n"
                f"ClassAssertion(<{EX}C> <{EX}i>)\n"
                f"ClassAssertion(<{EX}D> <{EX}j>)\n"
            )
            ours_i = Path(d) / "ours_i.real"
            ours_i.write_text(f"IND {EX}i\nTYPE {EX}i {EX}C\n")

            res_strict = self._run_ours_compare([
                "--task", "realization", "--strict", "--status", "0", "--name", "drop",
                "--konclude", str(ref_ij), "--report", str(rep), "--realization", str(ours_i),
            ])
            self.assertEqual(res_strict["outcome"], "differs")
            self.assertEqual(res_strict["onlyReference"], 1)
            self.assertFalse(res_strict["exactSignature"])

            res_perm = self._run_ours_compare([
                "--task", "realization", "--status", "0", "--name", "drop",
                "--konclude", str(ref_ij), "--report", str(rep), "--realization", str(ours_i),
            ])
            self.assertEqual(res_perm["outcome"], "equal-common")
            self.assertEqual(res_perm["signatureAgreement"], "common")
            self.assertFalse(res_perm["exactSignature"])

            # 2) Disjoint signatures: ref has C(i), ours has D(j) -> differs in BOTH modes
            ref_i = Path(d) / "ref_i.ofn"
            ref_i.write_text(f"Declaration(NamedIndividual(<{EX}i>))\nClassAssertion(<{EX}C> <{EX}i>)\n")
            ours_j = Path(d) / "ours_j.real"
            ours_j.write_text(f"IND {EX}j\nTYPE {EX}j {EX}D\n")
            for extra in ([], ["--strict"]):
                res = self._run_ours_compare([
                    "--task", "realization", *extra, "--status", "0", "--name", "disjoint",
                    "--konclude", str(ref_i), "--report", str(rep), "--realization", str(ours_j),
                ])
                self.assertEqual(res["outcome"], "differs")
                self.assertEqual(res["signatureAgreement"], "disjoint")
            self.assertFalse(DL_ORACLE.compare_realization(str(ref_i), str(ours_j), strict=False)["agree"])
            self.assertFalse(DL_ORACLE.compare_realization(str(ref_i), str(ours_j), strict=True)["agree"])

            # 3) Omitting an individual whose only type is owl:Thing
            ref_thing = Path(d) / "ref_thing.ofn"
            ref_thing.write_text(
                f"Declaration(NamedIndividual(<{EX}i>))\n"
                f"Declaration(NamedIndividual(<{EX}orphan>))\n"
                f"ClassAssertion(<{EX}C> <{EX}i>)\n"
                f"ClassAssertion(<{THING}> <{EX}orphan>)\n"
            )
            res_thing_strict = self._run_ours_compare([
                "--task", "realization", "--strict", "--status", "0", "--name", "orphan",
                "--konclude", str(ref_thing), "--report", str(rep), "--realization", str(ours_i),
            ])
            self.assertEqual(res_thing_strict["outcome"], "differs")
            res_thing_perm = self._run_ours_compare([
                "--task", "realization", "--status", "0", "--name", "orphan",
                "--konclude", str(ref_thing), "--report", str(rep), "--realization", str(ours_i),
            ])
            self.assertEqual(res_thing_perm["outcome"], "equal-common")

            # Sole owl:Thing-only individual omitted entirely -> differs even permissively
            ref_only_orphan = Path(d) / "ref_only_orphan.ofn"
            ref_only_orphan.write_text(
                f"Declaration(NamedIndividual(<{EX}orphan>))\n"
                f"ClassAssertion(<{THING}> <{EX}orphan>)\n"
            )
            ours_empty = Path(d) / "ours_empty.real"
            ours_empty.write_text("")
            rep_zero = Path(d) / "rep_zero.json"
            rep_zero.write_text(json.dumps({**base, "individuals": 0, "classAssertions": 0}))
            for extra in ([], ["--strict"]):
                res = self._run_ours_compare([
                    "--task", "realization", *extra, "--status", "0", "--name", "only_orphan",
                    "--konclude", str(ref_only_orphan), "--report", str(rep_zero), "--realization", str(ours_empty),
                ])
                self.assertEqual(res["outcome"], "differs")

            # 4) Oracle boundary rejects unrecognized verdict / realization content
            garbage = Path(d) / "garbage.txt"
            garbage.write_text("not an ontology\n")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(garbage))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(garbage))
            self.assertEqual(DL_ORACLE.main(["consistency", str(garbage), str(garbage)]), 2)
            self.assertEqual(DL_ORACLE.main(["realization", str(garbage), str(garbage)]), 2)

            bad_ref_res = self._run_ours_compare([
                "--task", "consistency", "--status", "0", "--name", "badref",
                "--konclude", str(garbage), "--report", str(rep),
            ])
            self.assertEqual(bad_ref_res["outcome"], "no-reference")
            bad_out_res = self._run_ours_compare([
                "--task", "realization", "--status", "0", "--name", "badout",
                "--konclude", str(ref_i), "--report", str(rep), "--realization", str(garbage),
            ])
            self.assertEqual(bad_out_res["outcome"], "failed")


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
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "r_agg", "task": "realization", "rounds": 2, "repeat": 1,
                "wallAligned": True, "hermit": "/bin/hermit", "hermitDir": None,
            }))
            # Round 1 realization outputs + HermiT refs
            (out / "hermit" / "o1.ofn").write_text(f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\n")
            (out / "hermit" / "o2.ofn").write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i2>))\n")
            (out / "r1" / "konclude" / "o1.t1.ofn").write_text(f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\n")
            (out / "r1" / "konclude" / "o2.t1.ofn").write_text(f"SubClassOf(<{THING}> <{NOTHING}>)\nDeclaration(NamedIndividual(<{EX}i2>))\n")
            (out / "r1" / "sparkles" / "o1.t1.real").write_text(f"IND {EX}i1\nTYPE {EX}i1 {EX}A\n")
            (out / "r1" / "sparkles" / "o2.t1.real").write_text(f"INCONSISTENT\nIND {EX}i2\n")

            log_lines = [
                "r1 hermit o1 t1 status=0 wallMs=10.0 runId=r_agg",
                "r1 hermit o2 t1 status=0 wallMs=10.0 runId=r_agg",
            ]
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
                    log_lines.append(f"r{rnd} sparkles {name} t1 status=0 wallMs={sms + 1.0} runId=r_agg")
                    log_lines.append(f"r{rnd} konclude {name} t1 status=0 wallMs={kms + 5.0} runId=r_agg")
            (out / "log.txt").write_text("\n".join(log_lines) + "\n")

            judged = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(len(judged), 2)
            for j in judged:
                self.assertEqual(j["runId"], "r_agg")
                self.assertEqual(j["reference"], "hermit")
                self.assertEqual(j["sparkles"]["outcome"], "equal")
                self.assertEqual(j["konclude"]["outcome"], "equal")

            rows = BENCH.analyze_run(str(out), "realization", strata_path=str(strata))
            by_name = {r["name"]: r for r in rows}
            self.assertEqual(by_name["o1"]["stratum"], "horn")
            self.assertAlmostEqual(by_name["o1"]["sparklesMedianMs"], 5.0)
            self.assertAlmostEqual(by_name["o1"]["koncludeMedianMs"], 22.0)
            self.assertAlmostEqual(by_name["o1"]["sparklesWallMedianMs"], 6.0)
            self.assertAlmostEqual(by_name["o1"]["koncludeWallMedianMs"], 27.0)
            self.assertNotIn("ratio", by_name["o1"])
            self.assertNotIn("processRatio", by_name["o1"])
            self.assertAlmostEqual(by_name["o1"]["wallRatio"], 6.0 / 27.0)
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
            # Round 1 & 2 temporary raw files and round 2 Sparkles temp files should be cleaned up
            self.assertFalse((out_dir / "r1" / "konclude" / "o1.t1.konclude.owx").exists())
            self.assertFalse((out_dir / "r2" / "konclude" / "o1.t1.konclude.owx").exists())
            self.assertFalse((out_dir / "r2" / "sparkles" / "o1.t1.real").exists())

            judged = BENCH.judge_run(str(out_dir), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged[0]["konclude"]["outcome"], "equal")
            rows = BENCH.analyze_run(str(out_dir), "realization")
            self.assertEqual(len(rows), 1)
            self.assertTrue(rows[0]["accepted"])
            self.assertTrue(rows[0]["outerWallComparable"])
            self.assertAlmostEqual(rows[0]["sparklesMedianMs"], 2.5)
            self.assertAlmostEqual(rows[0]["koncludeMedianMs"], 8.0)
            self.assertAlmostEqual(rows[0]["sparklesProcessMedianMs"], 3.5)
            self.assertAlmostEqual(rows[0]["koncludeProcessMedianMs"], 9.0)
            self.assertNotIn("ratio", rows[0])
            self.assertNotIn("processRatio", rows[0])
            self.assertIsNotNone(rows[0]["sparklesWallMedianMs"])
            self.assertIsNotNone(rows[0]["koncludeWallMedianMs"])
            self.assertIsNotNone(rows[0]["wallRatio"])

    def test_zero_byte_realization_admitted_and_missing_or_contradictory_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            # Zero-byte canonical realizations for a consistent ontology with 0 named individuals
            (out / "r1" / "sparkles" / "zero.t1.real").write_text("")
            (out / "r1" / "konclude" / "zero.t1.ofn").write_text("")
            (out / "r1" / "sparkles" / "zero.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0,
                "partial": {}, "tier": "el", "consistency": "consistent", "consistent": True,
                "individuals": 0, "classAssertions": 0, "readMs": 1.0,
                "classifyMs": [2.0], "classifyMedianMs": 2.0,
                "realizeMs": [0.1], "realizeMedianMs": 0.1,
                "totalReasonMs": [2.1], "totalReasonMedianMs": 2.1,
            }))
            (out / "r1" / "sparkles" / "zero.t1.err").write_text("")
            (out / "r1" / "konclude" / "zero.t1.json").write_text(json.dumps({
                "task": "realization", "consistent": True, "individuals": 0, "classAssertions": 0,
                "parseMs": [1.0], "totalMs": [5.0], "realizeMs": [4.0], "wallMs": [8.0],
            }))
            (out / "r1" / "konclude" / "zero.t1.err").write_text("")

            # Absent Sparkles output must still be rejected as failed
            (out / "r1" / "konclude" / "absent.t1.ofn").write_text("")
            (out / "r1" / "sparkles" / "absent.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0,
                "partial": {}, "tier": "el", "consistency": "consistent", "consistent": True,
                "individuals": 0, "classAssertions": 0,
            }))
            (out / "r1" / "sparkles" / "absent.t1.err").write_text("")
            (out / "r1" / "konclude" / "absent.t1.json").write_text(json.dumps({
                "task": "realization", "consistent": True, "individuals": 0, "classAssertions": 0,
            }))
            (out / "r1" / "konclude" / "absent.t1.err").write_text("")

            (out / "log.txt").write_text(
                "r1 sparkles zero t1 status=0 wallMs=5.0\n"
                "r1 konclude zero t1 status=0 wallMs=9.0\n"
                "r1 sparkles absent t1 status=0 wallMs=5.0\n"
                "r1 konclude absent t1 status=0 wallMs=9.0\n"
            )
            judged = {r["name"]: r for r in BENCH.judge_run(str(out), "realization", strict=True)}
            self.assertEqual(judged["zero"]["reference"], "konclude")
            self.assertEqual(judged["zero"]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged["zero"]["konclude"]["outcome"], "no-reference")
            self.assertEqual(judged["absent"]["sparkles"]["outcome"], "failed")

    def test_failed_live_hermit_does_not_override_konclude_and_hermit_dir_from_meta(self):
        with tempfile.TemporaryDirectory() as d:
            # Part 1: live HermiT timed out (status=124) leaving a nonempty partial artifact
            out = Path(d) / "run_live"
            (out / "hermit").mkdir(parents=True)
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            run_id = "abc123"
            (out / "run-meta.json").write_text(json.dumps({
                "runId": run_id, "task": "realization", "hermit": "/bin/hermit", "hermitDir": None,
            }))
            # Nonempty partial HermiT file missing C(i1) — would falsely mark Sparkles unsound if selected
            (out / "hermit" / "o1.ofn").write_text(f"Declaration(NamedIndividual(<{EX}i1>))\n")
            (out / "r1" / "konclude" / "o1.t1.ofn").write_text(
                f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}C> <{EX}i1>)\n"
            )
            (out / "r1" / "sparkles" / "o1.t1.real").write_text(f"IND {EX}i1\nTYPE {EX}i1 {EX}C\n")
            (out / "r1" / "sparkles" / "o1.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0,
                "partial": {}, "tier": "horn", "consistency": "consistent", "consistent": True,
                "individuals": 1, "classAssertions": 2,
            }))
            (out / "r1" / "sparkles" / "o1.t1.err").write_text("")
            (out / "r1" / "konclude" / "o1.t1.json").write_text(json.dumps({
                "task": "realization", "consistent": True, "individuals": 1, "classAssertions": 2,
            }))
            (out / "r1" / "konclude" / "o1.t1.err").write_text("")
            (out / "log.txt").write_text(
                f"r1 hermit o1 t1 status=124 wallMs=900000.0 runId={run_id}\n"
                f"r1 sparkles o1 t1 status=0 wallMs=10.0 runId={run_id}\n"
                f"r1 konclude o1 t1 status=0 wallMs=20.0 runId={run_id}\n"
            )
            judged = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["reference"], "konclude")
            self.assertEqual(judged[0]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged[0]["konclude"]["outcome"], "no-reference")

            # Part 2: run --hermit-dir recorded in run-meta.json is read by judge automatically
            ext_hermit = Path(d) / "ext_hermit"
            ext_hermit.mkdir()
            (ext_hermit / "o1.ofn").write_text(
                f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}C> <{EX}i1>)\n"
            )
            out2 = Path(d) / "run_ext"
            (out2 / "r1" / "sparkles").mkdir(parents=True)
            (out2 / "r1" / "konclude").mkdir(parents=True)
            (out2 / "run-meta.json").write_text(json.dumps({
                "runId": "run2", "task": "realization", "hermit": None, "hermitDir": str(ext_hermit),
            }))
            (out2 / "r1" / "konclude" / "o1.t1.ofn").write_text(
                f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}C> <{EX}i1>)\n"
            )
            (out2 / "r1" / "sparkles" / "o1.t1.real").write_text(f"IND {EX}i1\nTYPE {EX}i1 {EX}C\n")
            (out2 / "r1" / "sparkles" / "o1.t1.json").write_text((out / "r1" / "sparkles" / "o1.t1.json").read_text())
            (out2 / "r1" / "sparkles" / "o1.t1.err").write_text("")
            (out2 / "r1" / "konclude" / "o1.t1.json").write_text((out / "r1" / "konclude" / "o1.t1.json").read_text())
            (out2 / "r1" / "konclude" / "o1.t1.err").write_text("")
            (out2 / "log.txt").write_text(
                "r1 sparkles o1 t1 status=0 wallMs=10.0 runId=run2\n"
                "r1 konclude o1 t1 status=0 wallMs=20.0 runId=run2\n"
            )
            judged2 = BENCH.judge_run(str(out2), "realization", strict=True)
            self.assertEqual(judged2[0]["reference"], "hermit")
            self.assertEqual(judged2[0]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged2[0]["konclude"]["outcome"], "equal")

            # Strict propagation check in judge_run: dropped individual must be differs under --strict
            (out2 / "r1" / "sparkles" / "o1.t1.real").write_text("")
            (out2 / "r1" / "sparkles" / "o1.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0,
                "partial": {}, "tier": "horn", "consistency": "consistent", "consistent": True,
                "individuals": 0, "classAssertions": 0,
            }))
            judged_drop = BENCH.judge_run(str(out2), "realization", strict=True)
            self.assertEqual(judged_drop[0]["sparkles"]["outcome"], "differs")

    def test_analyze_excludes_failed_partial_and_differs_from_parity_geomeans(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            for rnd in (1, 2):
                (out / f"r{rnd}" / "sparkles").mkdir(parents=True)
                (out / f"r{rnd}" / "konclude").mkdir(parents=True)
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "rtest", "task": "realization", "rounds": 2, "repeat": 1, "wallAligned": True,
                "strata": {"ok_eq.owl": "horn", "bad_diff.owl": "horn", "bad_part.owl": "horn", "bad_fail.owl": "horn"},
            }))

            def write_pair(name, sms, kms, sp_read, k_total, s_wall, k_wall, complete=True, outside=0, r2_s_status=0):
                for rnd in (1, 2):
                    (out / f"r{rnd}" / "sparkles" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "complete": complete, "outside": outside, "rules": 0,
                        "partial": {}, "tier": "horn", "consistency": "consistent", "consistent": True,
                        "readMs": sp_read, "classifyMs": [sms], "classifyMedianMs": sms,
                        "realizeMs": [0.0], "realizeMedianMs": 0.0,
                        "totalReasonMs": [sms], "totalReasonMedianMs": sms,
                    }))
                    (out / f"r{rnd}" / "konclude" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "consistent": True,
                        "parseMs": [k_total - kms], "totalMs": [k_total], "realizeMs": [kms],
                        "wallMs": [k_wall],
                    }))
                return [
                    f"r1 sparkles {name} t1 status=0 wallMs={s_wall} runId=rtest",
                    f"r1 konclude {name} t1 status=0 wallMs={k_wall} runId=rtest",
                    f"r2 sparkles {name} t1 status={r2_s_status} wallMs={s_wall} runId=rtest",
                    f"r2 konclude {name} t1 status=0 wallMs={k_wall} runId=rtest",
                ]

            log_lines = []
            # Accepted: wallRatio=0.50 (15/30)
            log_lines += write_pair("ok_eq", 10.0, 20.0, 2.0, 24.0, 15.0, 30.0)
            # Fast wrong/partial/failed rows (wallRatio=0.02) that MUST NOT affect parity geomeans
            log_lines += write_pair("bad_diff", 1.0, 100.0, 1.0, 101.0, 2.0, 105.0)
            log_lines += write_pair("bad_part", 1.0, 100.0, 1.0, 101.0, 2.0, 105.0, complete=False, outside=2)
            log_lines += write_pair("bad_fail", 1.0, 100.0, 1.0, 101.0, 2.0, 105.0, r2_s_status=124)
            (out / "log.txt").write_text("\n".join(log_lines) + "\n")

            judge_rows = [
                {"runId": "rtest", "task": "realization", "name": "ok_eq", "threads": 1, "reference": "hermit",
                 "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"}},
                {"runId": "rtest", "task": "realization", "name": "bad_diff", "threads": 1, "reference": "hermit",
                 "sparkles": {"outcome": "differs"}, "konclude": {"outcome": "equal"}},
                {"runId": "rtest", "task": "realization", "name": "bad_part", "threads": 1, "reference": "hermit",
                 "sparkles": {"outcome": "sound"}, "konclude": {"outcome": "equal"}},
                {"runId": "rtest", "task": "realization", "name": "bad_fail", "threads": 1, "reference": "hermit",
                 "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"}},
            ]
            (out / "judge.jsonl").write_text("\n".join(json.dumps(r) for r in judge_rows) + "\n")

            rows = BENCH.analyze_run(str(out), "realization")
            by_name = {r["name"]: r for r in rows}
            self.assertTrue(by_name["ok_eq"]["accepted"])
            self.assertFalse(by_name["bad_diff"]["accepted"])
            self.assertEqual(by_name["bad_diff"]["rejectReason"], "sparkles-differs")
            self.assertFalse(by_name["bad_part"]["accepted"])
            self.assertEqual(by_name["bad_part"]["rejectReason"], "incomplete")
            self.assertFalse(by_name["bad_fail"]["accepted"])
            self.assertEqual(by_name["bad_fail"]["rejectReason"], "failed-round")

            md = BENCH.format_markdown(rows, "realization")
            # Summary row: 4 files, 1 accepted, 2 equal (ok_eq + r1-equal bad_fail), 1 sound, 0 unsound, 1 differs, 3 rejected;
            # Wall geomean and median must equal 0.50 (strictly from ok_eq, ignoring rejected rows!)
            self.assertIn("| `horn` | 1 | 4 | 1 | 2 | 1 | 0 | 1 | 3 | 0.50 | 0.50 | 0 | 1 |", md)
            self.assertIn("#### Excluded and diagnostic rows", md)
            self.assertIn("`sparkles-differs`", md)
            self.assertIn("`incomplete`", md)
            self.assertIn("`failed-round`", md)

    def test_konclude_permissive_realization_omitting_individual_is_equal_common_and_excluded(self):
        """P1-2: Sparkles + HermiT report urn:i + urn:extra; Konclude reports only urn:i.
        Under default (non-strict) judging, Konclude must be labeled equal-common and excluded
        from exact task-parity summaries."""
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            (out / "hermit").mkdir(parents=True)
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "p1_2", "task": "realization", "rounds": 1, "repeat": 1,
                "wallAligned": True, "hermit": "/bin/hermit", "hermitDir": None,
                "strata": {"o1.owl": "horn"},
            }))
            (out / "hermit" / "o1.ofn").write_text(
                "Declaration(NamedIndividual(<urn:i>))\n"
                "Declaration(NamedIndividual(<urn:extra>))\n"
                "ClassAssertion(<urn:C> <urn:i>)\n"
                "ClassAssertion(<urn:D> <urn:extra>)\n"
            )
            (out / "r1" / "sparkles" / "o1.t1.real").write_text(
                "IND urn:i\nIND urn:extra\nTYPE urn:i urn:C\nTYPE urn:extra urn:D\n"
            )
            (out / "r1" / "konclude" / "o1.t1.ofn").write_text(
                "Declaration(NamedIndividual(<urn:i>))\n"
                "ClassAssertion(<urn:C> <urn:i>)\n"
            )
            (out / "r1" / "sparkles" / "o1.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0,
                "partial": {}, "tier": "horn", "consistency": "consistent", "consistent": True,
                "readMs": 1.0, "classifyMs": [2.0], "classifyMedianMs": 2.0,
                "realizeMs": [0.5], "realizeMedianMs": 0.5,
                "totalReasonMs": [2.5], "totalReasonMedianMs": 2.5,
                "individuals": 2, "classAssertions": 4,
            }))
            (out / "r1" / "sparkles" / "o1.t1.err").write_text("")
            (out / "r1" / "konclude" / "o1.t1.json").write_text(json.dumps({
                "task": "realization", "consistent": True, "individuals": 1, "classAssertions": 2,
                "parseMs": [1.0], "totalMs": [5.0], "realizeMs": [4.0], "wallMs": [6.0],
            }))
            (out / "r1" / "konclude" / "o1.t1.err").write_text("")
            (out / "log.txt").write_text(
                "r1 hermit o1 t1 status=0 wallMs=10.0 runId=p1_2\n"
                "r1 sparkles o1 t1 status=0 wallMs=4.0 runId=p1_2\n"
                "r1 konclude o1 t1 status=0 wallMs=8.0 runId=p1_2\n"
            )

            # Default (non-strict) judging
            judged_perm = BENCH.judge_run(str(out), "realization", strict=False)
            self.assertEqual(len(judged_perm), 1)
            self.assertEqual(judged_perm[0]["sparkles"]["outcome"], "equal")
            self.assertEqual(judged_perm[0]["konclude"]["outcome"], "equal-common")
            self.assertEqual(judged_perm[0]["konclude"]["signatureAgreement"], "common")
            self.assertFalse(judged_perm[0]["konclude"]["exactSignature"])

            rows_perm = BENCH.analyze_run(str(out), "realization")
            self.assertEqual(len(rows_perm), 1)
            self.assertFalse(rows_perm[0]["accepted"])
            self.assertEqual(rows_perm[0]["rejectReason"], "konclude-equal-common")
            md_perm = BENCH.format_markdown(rows_perm, "realization")
            self.assertIn("| `horn` | 1 | 1 | 0 | 1 | 0 | 0 | 0 | 1 | – | – | 0 | 0 |", md_perm)
            self.assertIn("`konclude-equal-common`", md_perm)

            # Strict judging must mark Konclude as differs
            judged_strict = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(judged_strict[0]["konclude"]["outcome"], "differs")
            rows_strict = BENCH.analyze_run(str(out), "realization")
            self.assertFalse(rows_strict[0]["accepted"])
            self.assertEqual(rows_strict[0]["rejectReason"], "konclude-differs")

    def test_dl_oracle_rejects_malformed_functional_syntax_and_unknown_prefixes(self):
        """P2-1: Malformed functional-syntax lines and undeclared prefixes must raise ValueError."""
        with tempfile.TemporaryDirectory() as d:
            bad_decl = Path(d) / "bad_decl.ofn"
            bad_decl.write_text("Declaration(arbitrary error text)\n")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(bad_decl))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(bad_decl))

            bad_ca = Path(d) / "bad_ca.ofn"
            bad_ca.write_text("ClassAssertion(oops:C garbage <urn:i>)\n")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(bad_ca))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(bad_ca))

            # Unknown prefix without stray token must also be rejected
            unknown_pfx = Path(d) / "unknown_pfx.ofn"
            unknown_pfx.write_text("ClassAssertion(oops:C <urn:i>)\n")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(unknown_pfx))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(unknown_pfx))

            # Stray token with declared prefix must also be rejected
            stray_tok = Path(d) / "stray_tok.ofn"
            stray_tok.write_text("Prefix(ex:=<urn:ex:>)\nClassAssertion(ex:C garbage <urn:i>)\n")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(stray_tok))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(stray_tok))

            # Valid declared + built-in prefixes continue to parse
            good = Path(d) / "good.ofn"
            good.write_text(
                "Prefix(ex:=<urn:ex:>)\n"
                "Ontology(\n"
                "Declaration(NamedIndividual(ex:i))\n"
                "ClassAssertion(owl:Thing ex:i)\n"
                "ClassAssertion(ex:C ex:i)\n"
                ")\n"
            )
            self.assertEqual(DL_ORACLE.read_consistency(str(good)), "consistent")
            c, inds, types = DL_ORACLE.read_realization(str(good))
            self.assertTrue(c)
            self.assertEqual(inds, {"urn:ex:i"})
            self.assertEqual(types["urn:ex:i"], {THING, "urn:ex:C"})

    def test_zero_byte_realization_requires_explicit_zero_individuals_and_true_consistent(self):
        """P2-2: Missing `individuals` or `consistent` in producer report must reject 0-byte realization."""
        with tempfile.TemporaryDirectory() as d:
            empty = Path(d) / "empty.real"
            empty.write_text("")
            # Direct helper checks
            self.assertTrue(BENCH._valid_realization_file(str(empty), {"consistent": True, "individuals": 0}))
            self.assertFalse(BENCH._valid_realization_file(str(empty), {"consistent": True}))
            self.assertFalse(BENCH._valid_realization_file(str(empty), {"consistent": True, "individuals": None}))
            self.assertFalse(BENCH._valid_realization_file(str(empty), {"consistent": True, "individuals": False}))
            self.assertFalse(BENCH._valid_realization_file(str(empty), {"individuals": 0}))
            self.assertFalse(BENCH._valid_realization_file(str(empty), {"consistency": "consistent", "individuals": 0}))
            self.assertFalse(BENCH._valid_realization_file(
                str(empty), {"consistent": True, "consistency": "unknown", "individuals": 0}
            ))

            # Full judge_run fixture: two 0-byte files, Konclude report missing `individuals`,
            # Sparkles report missing both `consistent` and `individuals` -> must NOT produce equal!
            out = Path(d) / "run"
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            (out / "r1" / "sparkles" / "z.t1.real").write_text("")
            (out / "r1" / "konclude" / "z.t1.ofn").write_text("")
            (out / "r1" / "sparkles" / "z.t1.json").write_text(json.dumps({
                "task": "realization", "complete": True, "outside": 0, "rules": 0, "partial": {},
            }))
            (out / "r1" / "sparkles" / "z.t1.err").write_text("")
            (out / "r1" / "konclude" / "z.t1.json").write_text(json.dumps({
                "task": "realization", "consistent": True,
            }))
            (out / "r1" / "konclude" / "z.t1.err").write_text("")
            (out / "log.txt").write_text(
                "r1 sparkles z t1 status=0 wallMs=5.0\n"
                "r1 konclude z t1 status=0 wallMs=9.0\n"
            )
            judged = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["reference"], "none")
            self.assertEqual(judged[0]["sparkles"]["outcome"], "no-reference")
            self.assertEqual(judged[0]["konclude"]["outcome"], "failed")

            # Also verify ours-compare directly rejects missing `individuals` or missing `consistent`
            # even when given a valid 0-byte reference backed by explicit producer evidence
            valid_ref = Path(d) / "valid_ref.ofn"
            valid_ref.write_text("")
            valid_ref_rep = Path(d) / "valid_ref.json"
            valid_ref_rep.write_text(json.dumps({"task": "realization", "consistent": True, "individuals": 0}))
            for bad_rep in [
                {"complete": True, "outside": 0, "consistent": True},
                {"complete": True, "outside": 0, "consistent": True, "individuals": None},
                {"complete": True, "outside": 0, "individuals": 0},
                {"complete": True, "outside": 0, "consistent": True, "consistency": "unknown", "individuals": 0},
            ]:
                rp = Path(d) / "s_rep.json"
                rp.write_text(json.dumps(bad_rep))
                res = json.loads(subprocess.check_output([
                    sys.executable, str(ELK_DIR / "ours-compare.py"),
                    "--task", "realization", "--strict", "--status", "0", "--name", "z",
                    "--konclude", str(valid_ref), "--konclude-report", str(valid_ref_rep),
                    "--report", str(rp), "--realization", str(empty),
                ], text=True))
                self.assertEqual(res["outcome"], "failed", f"expected failed for {bad_rep}, got {res}")

    def test_stale_live_hermit_txt_and_stale_konclude_raw_file_rejected(self):
        """P2-3: Live HermiT classification must bind strictly to `.ofn` (never stale `.txt`),
        and Konclude must clear and require a fresh raw output file on every run."""
        with tempfile.TemporaryDirectory() as d:
            # Part 1: Live HermiT classification with both stale `.txt` and fresh `.ofn`
            h_dir = Path(d) / "hermit"
            h_dir.mkdir()
            (h_dir / "o1.txt").write_text("Declaration(Class(<urn:Stale>))\n")
            (h_dir / "o1.ofn").write_text("Declaration(Class(<urn:Fresh>))\n")
            chosen = BENCH.find_hermit_ref(str(h_dir), "o1", "classification", live_status=0, is_live=True)
            self.assertEqual(chosen, str(h_dir / "o1.ofn"))
            # If live `.ofn` is absent, stale `.txt` must NOT be selected
            (h_dir / "o1.ofn").unlink()
            chosen_missing = BENCH.find_hermit_ref(str(h_dir), "o1", "classification", live_status=0, is_live=True)
            self.assertIsNone(chosen_missing)

            # Part 2: Fake Konclude that exits 0 with valid log markers WITHOUT writing `-o`
            fake_noop = Path(d) / "fake_konclude_noop.py"
            fake_noop.write_text(f"""#!{sys.executable}
print("Ontology parsed in 1 ms.")
print("Total processing time: 4 ms.")
""")
            os.chmod(fake_noop, os.stat(fake_noop).st_mode | stat.S_IXUSR)
            inp = Path(d) / "in.ofn"
            inp.write_text("Prefix(:=<urn:ex:>)\nOntology(\nDeclaration(NamedIndividual(:i))\n)\n")

            # Stale implicit `.konclude.owx` beside `--realization` in konclude.py
            real_out = Path(d) / "out.ofn"
            stale_raw = Path(str(real_out) + ".konclude.owx")
            stale_raw.write_text(
                '<?xml version="1.0"?>'
                '<Ontology xmlns="http://www.w3.org/2002/07/owl#">'
                '<Declaration><NamedIndividual IRI="urn:stale"/></Declaration>'
                '<ClassAssertion><Class IRI="urn:Stale"/><NamedIndividual IRI="urn:stale"/></ClassAssertion>'
                "</Ontology>"
            )
            p = subprocess.run(
                [sys.executable, str(ELK_DIR / "konclude.py"), "run", "--konclude", str(fake_noop),
                 "--task", "realization", "--threads", "1", "--realization", str(real_out), str(inp)],
                capture_output=True, text=True,
            )
            self.assertNotEqual(p.returncode, 0, "konclude.py must fail when Konclude writes no raw file")
            self.assertFalse(stale_raw.exists(), "stale raw file must be cleared")
            self.assertFalse(real_out.exists(), "canonical output must not be published from stale raw")

            # Also verify ore-dl-bench.py run clears stale `.konclude.owx` and records status=1
            files_dir = Path(d) / "files"
            files_dir.mkdir()
            (files_dir / "o1.owl").write_text(inp.read_text())
            out_dir = Path(d) / "bench_out"
            (out_dir / "r1" / "konclude").mkdir(parents=True)
            stale_bench_raw = out_dir / "r1" / "konclude" / "o1.t1.konclude.owx"
            stale_bench_raw.write_text(
                '<?xml version="1.0"?><Ontology xmlns="http://www.w3.org/2002/07/owl#"/>'
            )
            fake_s = Path(d) / "fake_s.py"
            fake_s.write_text(f"""#!{sys.executable}
import json, sys
real = sys.argv[sys.argv.index("--realization") + 1]
open(real, "w").write("IND urn:ex:i\\n")
print(json.dumps({{"task": "realization", "complete": True, "outside": 0, "rules": 0,
                   "partial": {{}}, "consistency": "consistent", "consistent": True,
                   "readMs": 1.0, "classifyMs": [1.0], "classifyMedianMs": 1.0,
                   "realizeMs": [0.1], "realizeMedianMs": 0.1,
                   "totalReasonMs": [1.1], "totalReasonMedianMs": 1.1,
                   "individuals": 1, "classAssertions": 1}}))
""")
            os.chmod(fake_s, os.stat(fake_s).st_mode | stat.S_IXUSR)
            BENCH.main([
                "run", "--task", "realization",
                "--sparkles", str(fake_s), "--konclude", str(fake_noop),
                "--files-dir", str(files_dir), "--out", str(out_dir),
                "--threads", "1", "--rounds", "1", "--repeat", "1",
                "--timeout", "0", "--no-scope", "o1.owl",
            ])
            meta = json.loads((out_dir / "run-meta.json").read_text())
            statuses, _, _ = BENCH.parse_log_entries(str(out_dir / "log.txt"), run_id=meta["runId"])
            self.assertEqual(statuses[("r1", "konclude", "o1", 1)], 1)
            self.assertFalse(stale_bench_raw.exists())
            self.assertFalse((out_dir / "r1" / "konclude" / "o1.t1.ofn").exists())

    def test_aligned_timing_boundaries_across_rounds_and_arms(self):
        """P2-4: Verify Sparkles and Konclude execute identical native work+output across all
        rounds, canonical conversion runs outside timed Konclude runs, and ratios are computed
        strictly on aligned outer wallMs (never on mismatched inner metrics or repeat>1)."""
        with tempfile.TemporaryDirectory() as d:
            files_dir = Path(d) / "files"
            files_dir.mkdir()
            (files_dir / "o1.owl").write_text("Prefix(:=<urn:ex:>)\nOntology(\nDeclaration(Class(:A))\n)\n")
            s_log = Path(d) / "s_calls.jsonl"
            k_log = Path(d) / "k_calls.jsonl"

            fake_s = Path(d) / "fake_s.py"
            fake_s.write_text(f"""#!{sys.executable}
import json, sys
with open({str(s_log)!r}, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\\n")
out = sys.argv[sys.argv.index("--output") + 1]
open(out, "w").write("consistent\\n")
print(json.dumps({{
    "task": "consistency", "complete": True, "outside": 0, "rules": 0, "partial": {{}},
    "tier": "el", "consistency": "consistent", "consistent": True,
    "readMs": 1.0, "classifyMs": [2.0], "classifyMedianMs": 2.0, "writeMs": 0.2,
}}))
""")
            fake_k = Path(d) / "fake_k.py"
            fake_k.write_text(f"""#!{sys.executable}
import json, sys
with open({str(k_log)!r}, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\\n")
out = sys.argv[sys.argv.index("-o") + 1]
open(out, "w").write("true\\n")
print("Ontology parsed in 1 ms.")
print("Ontology 'o1' is consistent.")
print("Total processing time: 5 ms.")
""")
            for p in (fake_s, fake_k):
                os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)

            out_dir = Path(d) / "out_cons"
            BENCH.main([
                "run", "--task", "consistency",
                "--sparkles", str(fake_s), "--konclude", str(fake_k),
                "--files-dir", str(files_dir), "--out", str(out_dir),
                "--threads", "1", "--rounds", "2", "--repeat", "1",
                "--timeout", "0", "--no-scope", "o1.owl",
            ])
            s_calls = [json.loads(ln) for ln in s_log.read_text().splitlines()]
            k_calls = [json.loads(ln) for ln in k_log.read_text().splitlines()]
            self.assertEqual(len(s_calls), 2)
            self.assertEqual(len(k_calls), 2)
            # Sparkles writes --output in BOTH rounds; round 1 kept, round 2 cleaned up
            self.assertIn("--output", s_calls[0])
            self.assertIn("--output", s_calls[1])
            self.assertTrue((out_dir / "r1" / "sparkles" / "o1.t1.cons").is_file())
            self.assertFalse((out_dir / "r2" / "sparkles" / "o1.t1.cons").exists())
            # Konclude runs native binary directly with -o in BOTH rounds; raw cleaned up, r1 .cons kept
            self.assertEqual(k_calls[0][0], "consistency")
            self.assertEqual(k_calls[1][0], "consistency")
            self.assertIn("-o", k_calls[0])
            self.assertIn("-o", k_calls[1])
            self.assertTrue((out_dir / "r1" / "konclude" / "o1.t1.cons").is_file())
            self.assertFalse((out_dir / "r1" / "konclude" / "o1.t1.konclude.txt").exists())
            self.assertFalse((out_dir / "r2" / "konclude" / "o1.t1.konclude.txt").exists())

            BENCH.judge_run(str(out_dir), "consistency", strict=True)
            rows = BENCH.analyze_run(str(out_dir), "consistency")
            self.assertTrue(rows[0]["accepted"])
            self.assertTrue(rows[0]["outerWallComparable"])
            self.assertIsNotNone(rows[0]["wallRatio"])
            self.assertNotIn("ratio", rows[0])
            self.assertNotIn("processRatio", rows[0])

            # If repeat > 1 or wallAligned is False, wallRatio must NOT be computed and row rejected
            meta_path = out_dir / "run-meta.json"
            meta = json.loads(meta_path.read_text())
            meta["repeat"] = 3
            meta_path.write_text(json.dumps(meta))
            rows_r3 = BENCH.analyze_run(str(out_dir), "consistency")
            self.assertFalse(rows_r3[0]["outerWallComparable"])
            self.assertNotIn("wallRatio", rows_r3[0])
            self.assertFalse(rows_r3[0]["accepted"])
            self.assertEqual(rows_r3[0]["rejectReason"], "unaligned-timing")

    def test_analyzer_rejects_stale_judge_run_id_and_incomplete_later_round(self):
        """P2-5: Stale judge.jsonl `runId` and incomplete round 2+ Sparkles report must be rejected."""
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            for rnd in (1, 2):
                (out / f"r{rnd}" / "sparkles").mkdir(parents=True)
                (out / f"r{rnd}" / "konclude").mkdir(parents=True)
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "run_new", "task": "realization", "rounds": 2, "repeat": 1,
                "wallAligned": True, "strata": {"stale.owl": "horn", "inc_r2.owl": "horn"},
            }))

            def write_reports(name, r2_complete=True):
                for rnd in (1, 2):
                    (out / f"r{rnd}" / "sparkles" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "complete": True if rnd == 1 else r2_complete,
                        "outside": 0, "rules": 0, "partial": {}, "tier": "horn",
                        "consistency": "consistent", "consistent": True,
                        "readMs": 1.0, "classifyMs": [2.0], "classifyMedianMs": 2.0,
                        "realizeMs": [0.5], "realizeMedianMs": 0.5,
                        "totalReasonMs": [2.5], "totalReasonMedianMs": 2.5,
                    }))
                    (out / f"r{rnd}" / "konclude" / f"{name}.t1.json").write_text(json.dumps({
                        "task": "realization", "consistent": True,
                        "parseMs": [1.0], "totalMs": [9.0], "realizeMs": [8.0], "wallMs": [12.0],
                    }))

            write_reports("stale", r2_complete=True)
            write_reports("inc_r2", r2_complete=False)
            (out / "log.txt").write_text(
                "r1 sparkles stale t1 status=0 wallMs=4.0 runId=run_new\n"
                "r1 konclude stale t1 status=0 wallMs=12.0 runId=run_new\n"
                "r2 sparkles stale t1 status=0 wallMs=4.0 runId=run_new\n"
                "r2 konclude stale t1 status=0 wallMs=12.0 runId=run_new\n"
                "r1 sparkles inc_r2 t1 status=0 wallMs=4.0 runId=run_new\n"
                "r1 konclude inc_r2 t1 status=0 wallMs=12.0 runId=run_new\n"
                "r2 sparkles inc_r2 t1 status=0 wallMs=4.0 runId=run_new\n"
                "r2 konclude inc_r2 t1 status=0 wallMs=12.0 runId=run_new\n"
            )
            # stale has an old-runId equal verdict; inc_r2 has a current-runId equal verdict
            (out / "judge.jsonl").write_text("\n".join([
                json.dumps({
                    "runId": "run_old", "task": "realization", "name": "stale", "threads": 1,
                    "reference": "hermit",
                    "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"},
                }),
                json.dumps({
                    "runId": "run_new", "task": "realization", "name": "inc_r2", "threads": 1,
                    "reference": "hermit",
                    "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"},
                }),
            ]) + "\n")

            rows = {r["name"]: r for r in BENCH.analyze_run(str(out), "realization")}
            self.assertFalse(rows["stale"]["accepted"])
            self.assertEqual(rows["stale"]["rejectReason"], "stale-judge")
            self.assertIsNone(rows["stale"]["sparklesOutcome"])

            self.assertFalse(rows["inc_r2"]["accepted"])
            self.assertFalse(rows["inc_r2"]["sparklesComplete"])
            self.assertFalse(rows["inc_r2"]["complete"])
            self.assertEqual(rows["inc_r2"]["rejectReason"], "incomplete")

    def test_dl_oracle_iri_validation_builtin_prefix_protection_and_parens_in_iri(self):
        """R3 P2-2: Preserve built-in prefixes, validate IRIs per RFC 3987 §2.2, and allow
        legal parentheses inside angle-bracketed IRIs."""
        with tempfile.TemporaryDirectory() as d:
            # 1. Rebinding built-in prefixes (owl, rdf, rdfs, xsd) to another IRI must fail
            for pfx in ("owl", "rdf", "rdfs", "xsd"):
                shadow = Path(d) / f"shadow_{pfx}.ofn"
                shadow.write_text(
                    f"Prefix({pfx}:=<urn:shadow:>)\n"
                    "SubClassOf(owl:Thing owl:Nothing)\n"
                )
                with self.assertRaises(ValueError, msg=f"rebound {pfx} must fail read_consistency"):
                    DL_ORACLE.read_consistency(str(shadow))
                with self.assertRaises(ValueError, msg=f"rebound {pfx} must fail read_realization"):
                    DL_ORACLE.read_realization(str(shadow))

            # Re-declaring a built-in prefix with its exact canonical IRI remains legal
            canonical_owl = Path(d) / "canonical_owl.ofn"
            canonical_owl.write_text(
                "Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\n"
                "SubClassOf(owl:Thing owl:Nothing)\n"
            )
            self.assertEqual(DL_ORACLE.read_consistency(str(canonical_owl)), "inconsistent")
            c_canon, _, _ = DL_ORACLE.read_realization(str(canonical_owl))
            self.assertFalse(c_canon)

            # 2. Invalid IRIs per RFC 3987 §2.2 must be rejected in all functional positions
            for idx, bad_iri in enumerate([
                "urn:bad|iri",
                "urn:bad\\iri",
                "urn:bad^iri",
                "urn:bad{iri}",
                'urn:bad"iri',
                "urn:bad`iri",
                "urn:bad%2G",
                "noscheme",
                "urn:a#b#c",
                "urn:a[0]",
            ]):
                bad_file = Path(d) / f"bad_iri_{idx}.ofn"
                bad_file.write_text(f"ClassAssertion(<{bad_iri}> <urn:i>)\n")
                with self.assertRaises(ValueError, msg=f"invalid IRI {bad_iri!r} must fail read_consistency"):
                    DL_ORACLE.read_consistency(str(bad_file))
                with self.assertRaises(ValueError, msg=f"invalid IRI {bad_iri!r} must fail read_realization"):
                    DL_ORACLE.read_realization(str(bad_file))

            # 3. Legal parentheses inside angle-bracketed IRIs must be parsed cleanly
            parens = Path(d) / "parens.ofn"
            parens.write_text(
                "Ontology(<urn:ont(1)>\n"
                "Declaration(NamedIndividual(<urn:i(1)>))\n"
                "Declaration(Class(<urn:a(b)>))\n"
                "SubClassOf(<urn:a(b)> <urn:c(d)>)\n"
                "EquivalentClasses(<urn:c(d)> <urn:e(f)>)\n"
                "ClassAssertion(<urn:a(b)> <urn:i(1)>)\n"
                ")\n"
            )
            self.assertEqual(DL_ORACLE.read_consistency(str(parens)), "consistent")
            c_ok, inds_ok, types_ok = DL_ORACLE.read_realization(str(parens))
            self.assertTrue(c_ok)
            self.assertEqual(inds_ok, {"urn:i(1)"})
            self.assertEqual(types_ok["urn:i(1)"], {THING, "urn:a(b)"})

    def test_blank_only_realization_and_unbacked_standalone_zero_byte_references_rejected(self):
        """R3 P2-3: Blank-only realization files and standalone zero-byte references without
        explicit producer evidence (`consistent is True` and integer `individuals == 0`) must
        never be certified as equal."""
        with tempfile.TemporaryDirectory() as d:
            # 1. Benchmark fixture: both realization files contain " \n" and both arms have
            #    only {"complete": true} -> must NOT produce equal or enter accepted summary.
            out = Path(d) / "run_blank"
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "r_blank", "task": "realization", "rounds": 1, "repeat": 1,
                "wallAligned": True, "strata": {"b.owl": "horn"},
            }))
            (out / "r1" / "sparkles" / "b.t1.real").write_text(" \n")
            (out / "r1" / "konclude" / "b.t1.ofn").write_text(" \n")
            (out / "r1" / "sparkles" / "b.t1.json").write_text(json.dumps({"complete": True}))
            (out / "r1" / "sparkles" / "b.t1.err").write_text("")
            (out / "r1" / "konclude" / "b.t1.json").write_text(json.dumps({"complete": True}))
            (out / "r1" / "konclude" / "b.t1.err").write_text("")
            (out / "log.txt").write_text(
                "r1 sparkles b t1 status=0 wallMs=5.0 runId=r_blank\n"
                "r1 konclude b t1 status=0 wallMs=10.0 runId=r_blank\n"
            )
            judged = BENCH.judge_run(str(out), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["reference"], "none")
            self.assertEqual(judged[0]["sparkles"]["outcome"], "no-reference")
            self.assertEqual(judged[0]["konclude"]["outcome"], "failed")
            rows = BENCH.analyze_run(str(out), "realization")
            self.assertEqual(len(rows), 1)
            self.assertFalse(rows[0]["accepted"])

            # 2. Standalone ours-compare.py: zero-byte and blank-only --konclude / --hermit
            #    references without a producer report must return no-reference even against a
            #    verified empty Sparkles result.
            s_empty = Path(d) / "s_empty.real"
            s_empty.write_text("")
            s_blank = Path(d) / "s_blank.real"
            s_blank.write_text(" \n")
            s_ok_rep = Path(d) / "s_ok.json"
            s_ok_rep.write_text(json.dumps({
                "complete": True, "outside": 0, "rules": 0, "partial": {},
                "consistency": "consistent", "consistent": True, "individuals": 0,
            }))
            s_min_rep = Path(d) / "s_min.json"
            s_min_rep.write_text(json.dumps({"complete": True}))

            ref_zero = Path(d) / "ref_zero.ofn"
            ref_zero.write_text("")
            ref_blank = Path(d) / "ref_blank.ofn"
            ref_blank.write_text(" \n")
            ref_ok_rep = Path(d) / "ref_ok.json"
            ref_ok_rep.write_text(json.dumps({"task": "realization", "consistent": True, "individuals": 0}))
            ref_bad_rep = Path(d) / "ref_bad.json"
            ref_bad_rep.write_text(json.dumps({"complete": True}))

            for flag, rep_flag in [("--konclude", "--konclude-report"), ("--hermit", "--hermit-report")]:
                for ref_path in (ref_zero, ref_blank):
                    # No producer report -> no-reference
                    res_no_rep = json.loads(subprocess.check_output([
                        sys.executable, str(ELK_DIR / "ours-compare.py"),
                        "--task", "realization", "--strict", "--status", "0", "--name", "z",
                        flag, str(ref_path), "--report", str(s_ok_rep), "--realization", str(s_empty),
                    ], text=True))
                    self.assertEqual(res_no_rep["outcome"], "no-reference", res_no_rep)

                    # Uncertified producer report -> no-reference
                    res_bad_rep = json.loads(subprocess.check_output([
                        sys.executable, str(ELK_DIR / "ours-compare.py"),
                        "--task", "realization", "--strict", "--status", "0", "--name", "z",
                        flag, str(ref_path), rep_flag, str(ref_bad_rep),
                        "--report", str(s_ok_rep), "--realization", str(s_empty),
                    ], text=True))
                    self.assertEqual(res_bad_rep["outcome"], "no-reference", res_bad_rep)

                    # Certified reference + blank-only Sparkles with {"complete": true} -> failed
                    res_blank_s = json.loads(subprocess.check_output([
                        sys.executable, str(ELK_DIR / "ours-compare.py"),
                        "--task", "realization", "--strict", "--status", "0", "--name", "z",
                        flag, str(ref_path), rep_flag, str(ref_ok_rep),
                        "--report", str(s_min_rep), "--realization", str(s_blank),
                    ], text=True))
                    self.assertEqual(res_blank_s["outcome"], "failed", res_blank_s)

                    # Certified reference + certified empty Sparkles -> equal
                    res_both_ok = json.loads(subprocess.check_output([
                        sys.executable, str(ELK_DIR / "ours-compare.py"),
                        "--task", "realization", "--strict", "--status", "0", "--name", "z",
                        flag, str(ref_path), rep_flag, str(ref_ok_rep),
                        "--report", str(s_ok_rep), "--realization", str(s_empty),
                    ], text=True))
                    self.assertEqual(res_both_ok["outcome"], "equal", res_both_ok)

    def test_prelaunch_cleanup_propagates_permission_error_instead_of_reusing_stale_raw(self):
        """R3 P2-4: Prelaunch unlink failure (PermissionError) must abort cleanly rather than
        reusing a stale raw output file in both konclude.py and ore-dl-bench.py."""
        from unittest import mock

        with tempfile.TemporaryDirectory() as d:
            fake_noop = Path(d) / "fake_noop.py"
            fake_noop.write_text(f"""#!{sys.executable}
print("Ontology parsed in 1 ms.")
print("Ontology 'o1' is consistent.")
print("Total processing time: 4 ms.")
""")
            os.chmod(fake_noop, os.stat(fake_noop).st_mode | stat.S_IXUSR)
            inp = Path(d) / "o1.owl"
            inp.write_text("Prefix(:=<urn:ex:>)\nOntology(\nDeclaration(Class(:A))\n)\n")

            # 1. konclude.py run: simulated PermissionError when unlinking stale raw file
            out_cons = Path(d) / "out.cons"
            stale_raw = Path(str(out_cons) + ".konclude.txt")
            stale_raw.write_text("true\n")
            real_unlink = os.unlink

            def deny_stale(path, *args, **kwargs):
                if os.path.abspath(path) == os.path.abspath(stale_raw):
                    raise PermissionError(13, "Permission denied", path)
                return real_unlink(path, *args, **kwargs)

            k_args = KONCLUDE.build_parser().parse_args([
                "run", "--konclude", str(fake_noop), "--task", "consistency",
                "--threads", "1", "--output", str(out_cons), str(inp),
            ])
            with mock.patch("os.unlink", side_effect=deny_stale):
                with self.assertRaises(PermissionError):
                    KONCLUDE.run(k_args)
            self.assertFalse(out_cons.exists(), "canonical output must not be written after unlink error")

            # Also verify konclude.py subprocess exits non-zero on a real read-only directory
            if os.geteuid() != 0:
                ro_dir = Path(d) / "ro_konclude"
                ro_dir.mkdir()
                ro_out = ro_dir / "out.cons"
                ro_raw = Path(str(ro_out) + ".konclude.txt")
                ro_raw.write_text("true\n")
                os.chmod(ro_dir, 0o555)
                try:
                    proc = subprocess.run(
                        [sys.executable, str(ELK_DIR / "konclude.py"), "run",
                         "--konclude", str(fake_noop), "--task", "consistency",
                         "--threads", "1", "--output", str(ro_out), str(inp)],
                        capture_output=True, text=True,
                    )
                    self.assertNotEqual(proc.returncode, 0)
                    self.assertFalse(ro_out.exists())
                finally:
                    os.chmod(ro_dir, 0o755)

            # 2. ore-dl-bench.py direct native Konclude launch: PermissionError on stale raw
            files_dir = Path(d) / "files"
            files_dir.mkdir()
            (files_dir / "o1.owl").write_text(inp.read_text())
            bench_out = Path(d) / "bench_out"
            k_dir = bench_out / "r1" / "konclude"
            k_dir.mkdir(parents=True)
            stale_bench_raw = k_dir / "o1.t1.konclude.txt"
            stale_bench_raw.write_text("true\n")

            fake_s = Path(d) / "fake_s.py"
            fake_s.write_text(f"""#!{sys.executable}
import json, sys
out = sys.argv[sys.argv.index("--output") + 1]
open(out, "w").write("consistent\\n")
print(json.dumps({{"task": "consistency", "complete": True, "outside": 0, "rules": 0,
                   "partial": {{}}, "consistency": "consistent", "consistent": True,
                   "readMs": 1.0, "classifyMs": [1.0], "classifyMedianMs": 1.0}}))
""")
            os.chmod(fake_s, os.stat(fake_s).st_mode | stat.S_IXUSR)

            def deny_bench_stale(path, *args, **kwargs):
                if os.path.abspath(path) == os.path.abspath(stale_bench_raw):
                    raise PermissionError(13, "Permission denied", path)
                return real_unlink(path, *args, **kwargs)

            with mock.patch("os.unlink", side_effect=deny_bench_stale):
                with self.assertRaises(PermissionError):
                    BENCH.main([
                        "run", "--task", "consistency",
                        "--sparkles", str(fake_s), "--konclude", str(fake_noop),
                        "--files-dir", str(files_dir), "--out", str(bench_out),
                        "--threads", "1", "--rounds", "1", "--repeat", "1",
                        "--timeout", "0", "--no-scope", "o1.owl",
                    ])
            # Konclude must not have produced a status=0 log entry or canonical output
            log_text = (bench_out / "log.txt").read_text() if (bench_out / "log.txt").exists() else ""
            self.assertNotIn("r1 konclude o1 t1 status=0", log_text)
            self.assertFalse((k_dir / "o1.t1.cons").exists())

    def test_analyzer_rejects_metadata_backed_judge_row_omitting_task(self):
        """R3 P2-5: A metadata-backed judge.jsonl row carrying the current runId but omitting
        `task` (or setting it to None) must be rejected and must not authorize a timing ratio."""
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "run"
            (out / "r1" / "sparkles").mkdir(parents=True)
            (out / "r1" / "konclude").mkdir(parents=True)
            (out / "run-meta.json").write_text(json.dumps({
                "runId": "run_cur", "task": "consistency", "rounds": 1, "repeat": 1,
                "wallAligned": True, "strata": {"no_task.owl": "horn", "null_task.owl": "horn"},
            }))
            for name in ("no_task", "null_task"):
                (out / "r1" / "sparkles" / f"{name}.t1.json").write_text(json.dumps({
                    "task": "consistency", "complete": True, "outside": 0, "rules": 0,
                    "partial": {}, "tier": "horn", "consistency": "consistent", "consistent": True,
                    "readMs": 1.0, "classifyMs": [2.0], "classifyMedianMs": 2.0,
                }))
                (out / "r1" / "konclude" / f"{name}.t1.json").write_text(json.dumps({
                    "task": "consistency", "consistent": True,
                    "parseMs": [1.0], "totalMs": [5.0], "consistencyMs": [4.0], "wallMs": [10.0],
                }))
            (out / "log.txt").write_text(
                "r1 sparkles no_task t1 status=0 wallMs=5.0 runId=run_cur\n"
                "r1 konclude no_task t1 status=0 wallMs=10.0 runId=run_cur\n"
                "r1 sparkles null_task t1 status=0 wallMs=5.0 runId=run_cur\n"
                "r1 konclude null_task t1 status=0 wallMs=10.0 runId=run_cur\n"
            )
            (out / "judge.jsonl").write_text("\n".join([
                json.dumps({
                    "runId": "run_cur", "name": "no_task", "threads": 1,
                    "reference": "hermit",
                    "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"},
                }),
                json.dumps({
                    "runId": "run_cur", "task": None, "name": "null_task", "threads": 1,
                    "reference": "hermit",
                    "sparkles": {"outcome": "equal"}, "konclude": {"outcome": "equal"},
                }),
            ]) + "\n")

            rows = BENCH.analyze_run(str(out), "consistency")
            by_name = {r["name"]: r for r in rows}
            for name in ("no_task", "null_task"):
                self.assertFalse(by_name[name]["accepted"])
                self.assertEqual(by_name[name]["rejectReason"], "stale-judge")
                self.assertIsNone(by_name[name]["sparklesOutcome"])
            md = BENCH.format_markdown(rows, "consistency")
            self.assertIn("| `horn` | 1 | 2 | 0 | 0 | 0 | 0 | 0 | 2 | – | – | 0 | 0 |", md)

    def test_dl_oracle_authority_ip_literal_port_and_unicode_ucschar_tokenization(self):
        """R4 P2-1: Strictly validate IP-literal hosts and ASCII ports per RFC 3987 §2.2,
        and preserve enclosed IRIs containing legal ucschar characters like U+00A0."""
        with tempfile.TemporaryDirectory() as d:
            # 1. Invalid authorities: malformed IP-literal and non-ASCII port digits
            for idx, bad_iri in enumerate([
                "http://[garbage]/C",
                "http://[fe80::1%eth0]/C",
                "http://[v1.]/C",
                "http://[v.abc]/C",
                "http://[vG.abc]/C",
                "http://[]/C",
                "http://[::1]extra/C",
                "http://example.org:\u00b2/C",
                "http://example.org:\u0660/C",
                "http://[::1]:\u00b2/C",
            ]):
                bad_file = Path(d) / f"bad_auth_{idx}.ofn"
                bad_file.write_text(f"ClassAssertion(<{bad_iri}> <urn:i>)\n", encoding="utf-8")
                with self.assertRaises(ValueError, msg=f"{bad_iri!r} must fail read_consistency"):
                    DL_ORACLE.read_consistency(str(bad_file))
                with self.assertRaises(ValueError, msg=f"{bad_iri!r} must fail read_realization"):
                    DL_ORACLE.read_realization(str(bad_file))

            # 2. Valid IPv6, IPvFuture, ASCII port, and legal ucschar U+00A0 inside enclosed IRIs
            good_file = Path(d) / "valid_auth_and_nbsp.ofn"
            nbsp_cls = "urn:foo\u00a0bar"
            nbsp_ind = "urn:ind\u00a01"
            ipv6_cls = "http://[2001:db8::1]:8080/C"
            ipvfut_cls = "http://[v1.fe80::1+en0]/D"
            good_file.write_text(
                f"Ontology(<urn:ont\u00a01>\n"
                f"Prefix(ex:=<urn:pfx\u00a01:>)\n"
                f"Declaration(NamedIndividual(<{nbsp_ind}>))\n"
                f"ClassAssertion(<{nbsp_cls}> <{nbsp_ind}>)\n"
                f"ClassAssertion(<{ipv6_cls}> <{nbsp_ind}>)\n"
                f"ClassAssertion(<{ipvfut_cls}> <{nbsp_ind}>)\n"
                f"ClassAssertion(ex:E <{nbsp_ind}>)\n"
                ")\n",
                encoding="utf-8",
            )
            self.assertEqual(DL_ORACLE.read_consistency(str(good_file)), "consistent")
            c_ok, inds_ok, types_ok = DL_ORACLE.read_realization(str(good_file))
            self.assertTrue(c_ok)
            self.assertEqual(inds_ok, {nbsp_ind})
            self.assertEqual(
                types_ok[nbsp_ind],
                {THING, nbsp_cls, ipv6_cls, ipvfut_cls, "urn:pfx\u00a01:E"},
            )

            # Matching el_classify realization file with U+00A0 in IRIs must also agree
            ours_nbsp = Path(d) / "ours_nbsp.real"
            ours_nbsp.write_text(
                f"IND {nbsp_ind}\n"
                f"TYPE {nbsp_ind} {nbsp_cls}\n"
                f"TYPE {nbsp_ind} {ipv6_cls}\n"
                f"TYPE {nbsp_ind} {ipvfut_cls}\n"
                f"TYPE {nbsp_ind} urn:pfx\u00a01:E\n",
                encoding="utf-8",
            )
            self.assertEqual(DL_ORACLE.read_consistency(str(ours_nbsp)), "consistent")
            cmp_res = DL_ORACLE.compare_realization(str(good_file), str(ours_nbsp), strict=True)
            self.assertTrue(cmp_res["agree"], cmp_res)
            self.assertTrue(cmp_res["exactSignature"])

            # ASCII space inside angle-bracketed IRI must still be rejected
            ascii_sp = Path(d) / "ascii_space.ofn"
            ascii_sp.write_text("ClassAssertion(<urn:foo bar> <urn:i>)\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                DL_ORACLE.read_consistency(str(ascii_sp))
            with self.assertRaises(ValueError):
                DL_ORACLE.read_realization(str(ascii_sp))

    def test_dl_oracle_realization_cli_requires_producer_reports_for_blank_files(self):
        """R4 P2-2: Standalone `dl-oracle.py realization --strict` must reject blank/0-byte
        realization files unless each blank input is corroborated by a producer report
        confirming `consistent is True` and exact integer `individuals == 0`."""
        with tempfile.TemporaryDirectory() as d:
            blank_ref = Path(d) / "blank_ref.ofn"
            blank_ref.write_text(" \n\t")
            zero_other = Path(d) / "zero_other.real"
            zero_other.write_text("")
            nonblank_ref = Path(d) / "nonblank_ref.ofn"
            nonblank_ref.write_text(
                f"Declaration(NamedIndividual(<{EX}i1>))\nClassAssertion(<{EX}A> <{EX}i1>)\n"
            )

            ok_rep = Path(d) / "ok_rep.json"
            ok_rep.write_text(json.dumps({
                "task": "realization", "consistency": "consistent", "consistent": True, "individuals": 0,
            }))

            def run_cli(*args):
                return subprocess.run(
                    [sys.executable, str(ELK_DIR / "dl-oracle.py"), "realization", "--strict", *args],
                    capture_output=True, text=True,
                )

            # 1. Both blank with no reports -> exit 2, no certified JSON on stdout
            p_none = run_cli(str(blank_ref), str(zero_other))
            self.assertEqual(p_none.returncode, 2, p_none.stdout + p_none.stderr)
            self.assertEqual(p_none.stdout.strip(), "")

            # 2. Only one blank file backed -> exit 2
            p_half = run_cli("--ref-report", str(ok_rep), str(blank_ref), str(zero_other))
            self.assertEqual(p_half.returncode, 2, p_half.stdout + p_half.stderr)
            self.assertEqual(p_half.stdout.strip(), "")

            # 3. Invalid / non-exact producer reports -> exit 2
            for idx, bad_obj in enumerate([
                {"complete": True},
                {"consistent": True},
                {"consistent": True, "individuals": None},
                {"consistent": True, "individuals": False},
                {"consistent": True, "individuals": 1},
                {"consistency": "consistent", "individuals": 0},
                {"consistent": True, "consistency": "unknown", "individuals": 0},
                {"consistent": False, "individuals": 0},
            ]):
                bad_rep = Path(d) / f"bad_rep_{idx}.json"
                bad_rep.write_text(json.dumps(bad_obj))
                p_bad = run_cli(
                    "--ref-report", str(bad_rep),
                    "--other-report", str(ok_rep),
                    str(blank_ref), str(zero_other),
                )
                self.assertEqual(p_bad.returncode, 2, f"expected exit 2 for {bad_obj}: {p_bad.stdout} {p_bad.stderr}")
                self.assertEqual(p_bad.stdout.strip(), "")

            # 4. Both blank files backed by valid producer reports -> exit 0, agree & exactSignature
            p_ok = run_cli(
                "--ref-report", str(ok_rep),
                "--other-report", str(ok_rep),
                str(blank_ref), str(zero_other),
            )
            self.assertEqual(p_ok.returncode, 0, p_ok.stderr)
            rep_ok = json.loads(p_ok.stdout)
            self.assertTrue(rep_ok["agree"])
            self.assertTrue(rep_ok["exactSignature"])
            self.assertTrue(rep_ok["referenceConsistent"])
            self.assertTrue(rep_ok["otherConsistent"])
            self.assertEqual(rep_ok["individuals"], 0)

            # 5. Non-blank ref vs blank other: rejected without --other-report, differs with it
            p_unbacked_other = run_cli(str(nonblank_ref), str(zero_other))
            self.assertEqual(p_unbacked_other.returncode, 2)
            p_backed_diff = run_cli("--other-report", str(ok_rep), str(nonblank_ref), str(zero_other))
            self.assertEqual(p_backed_diff.returncode, 1, p_backed_diff.stderr)
            rep_diff = json.loads(p_backed_diff.stdout)
            self.assertFalse(rep_diff["agree"])
            self.assertEqual(rep_diff["onlyReference"], 1)

    def test_whitespace_only_konclude_raw_realization_rejected_in_wrapper_and_bench(self):
        """R4 P2-3: A Konclude stub that exits 0, prints timing markers, and writes only
        whitespace (' \\n\\t') to its raw output file must be rejected before conversion and
        before recording successful timing rounds in both konclude.py and ore-dl-bench.py."""
        with tempfile.TemporaryDirectory() as d:
            inp = Path(d) / "empty_ont.owl"
            inp.write_text("Ontology(\n)\n")

            fake_blank_k = Path(d) / "fake_blank_konclude.py"
            fake_blank_k.write_text(f"""#!{sys.executable}
import sys
out = sys.argv[sys.argv.index("-o") + 1]
print("Ontology parsed in 1 ms.")
open(out, "w", encoding="utf-8").write(" \\n\\t")
print("Total processing time: 5 ms.")
""")
            os.chmod(fake_blank_k, os.stat(fake_blank_k).st_mode | stat.S_IXUSR)

            # 1. Direct convert_realization must also reject whitespace-only raw files
            blank_raw = Path(d) / "blank_raw.owx"
            blank_raw.write_text(" \n\t")
            with self.assertRaises(ValueError):
                KONCLUDE.convert_realization(str(blank_raw), str(Path(d) / "conv_out.ofn"), str(inp))
            self.assertFalse((Path(d) / "conv_out.ofn").exists())

            # 2. konclude.py run wrapper must fail, emit no JSON, and write no canonical output
            wrap_out = Path(d) / "wrap.ofn"
            p_wrap = subprocess.run(
                [
                    sys.executable, str(ELK_DIR / "konclude.py"), "run",
                    "--konclude", str(fake_blank_k),
                    "--task", "realization",
                    "--threads", "1",
                    "--realization", str(wrap_out),
                    str(inp),
                ],
                capture_output=True, text=True,
            )
            self.assertNotEqual(p_wrap.returncode, 0, f"expected konclude.py failure, got stdout={p_wrap.stdout!r}")
            self.assertEqual(p_wrap.stdout.strip(), "")
            self.assertFalse(wrap_out.exists())
            self.assertFalse(Path(str(wrap_out) + ".konclude.owx").exists())

            # 3. Native ore-dl-bench.py run + judge + analyze with a verified empty Sparkles
            #    must reject Konclude rounds, never emit equal, and never accept a timing ratio.
            files_dir = Path(d) / "files"
            files_dir.mkdir()
            (files_dir / "empty_ont.owl").write_text("Ontology(\n)\n")

            fake_empty_s = Path(d) / "fake_empty_sparkles.py"
            fake_empty_s.write_text(f"""#!{sys.executable}
import json, sys
real = sys.argv[sys.argv.index("--realization") + 1]
open(real, "w", encoding="utf-8").write("")
print(json.dumps({{
    "task": "realization", "complete": True, "outside": 0, "rules": 0, "partial": {{}},
    "tier": "el", "consistency": "consistent", "consistent": True,
    "readMs": 0.5, "classifyMs": [1.0], "classifyMedianMs": 1.0,
    "realizeMs": [0.1], "realizeMedianMs": 0.1,
    "totalReasonMs": [1.1], "totalReasonMedianMs": 1.1,
    "individuals": 0, "classAssertions": 0,
}}))
""")
            os.chmod(fake_empty_s, os.stat(fake_empty_s).st_mode | stat.S_IXUSR)

            out_dir = Path(d) / "bench_out"
            rc = BENCH.main([
                "run", "--task", "realization",
                "--sparkles", str(fake_empty_s),
                "--konclude", str(fake_blank_k),
                "--files-dir", str(files_dir),
                "--out", str(out_dir),
                "--threads", "1",
                "--rounds", "2",
                "--repeat", "1",
                "--timeout", "0",
                "--no-scope",
                "empty_ont.owl",
            ])
            self.assertEqual(rc, 0)
            meta = json.loads((out_dir / "run-meta.json").read_text())
            statuses, _, _ = BENCH.parse_log_entries(str(out_dir / "log.txt"), run_id=meta["runId"])
            self.assertEqual(statuses[("r1", "konclude", "empty_ont", 1)], 1)
            self.assertEqual(statuses[("r2", "konclude", "empty_ont", 1)], 1)
            self.assertFalse((out_dir / "r1" / "konclude" / "empty_ont.t1.ofn").exists())
            self.assertFalse((out_dir / "r1" / "konclude" / "empty_ont.t1.json").exists())
            self.assertFalse((out_dir / "r2" / "konclude" / "empty_ont.t1.json").exists())

            judged = BENCH.judge_run(str(out_dir), "realization", strict=True)
            self.assertEqual(len(judged), 1)
            self.assertEqual(judged[0]["reference"], "none")
            self.assertEqual(judged[0]["sparkles"]["outcome"], "no-reference")
            self.assertEqual(judged[0]["konclude"]["outcome"], "failed")

            rows = BENCH.analyze_run(str(out_dir), "realization")
            self.assertEqual(len(rows), 1)
            self.assertFalse(rows[0]["accepted"])
            self.assertEqual(rows[0]["rejectReason"], "failed-round")
            self.assertNotIn("wallRatio", rows[0])


if __name__ == "__main__":
    unittest.main()

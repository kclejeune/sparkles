import hashlib
import importlib.util
import json
import os
import tempfile
import unittest
import zipfile
from pathlib import Path


def _load_ore_dl():
    path = Path(__file__).resolve().with_name("ore-dl.py")
    spec = importlib.util.spec_from_file_location("ore_dl", path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ore_dl = _load_ore_dl()


class RepairInvalidIrisTests(unittest.TestCase):
    def test_encodes_invalid_chars_in_iris(self):
        src = (
            "Prefix(:=<http://example.org/base#>)\n"
            "Ontology(<http://example.org/ont>\n"
            "  SubClassOf(<http://example.org/a[0]> <http://example.org/b#c[1]d\ufffde>)\n"
            '  DataPropertyAssertion(:p :i "val [0]"^^<http://example.org/dt[\ufffd]>)\n'
            ")\n"
        )
        expected = (
            "Prefix(:=<http://example.org/base#>)\n"
            "Ontology(<http://example.org/ont>\n"
            "  SubClassOf(<http://example.org/a%5B0%5D> <http://example.org/b#c%5B1%5Dd%EF%BF%BDe>)\n"
            '  DataPropertyAssertion(:p :i "val [0]"^^<http://example.org/dt%5B%EF%BF%BD%5D>)\n'
            ")\n"
        )
        repaired, counts = ore_dl.repair_invalid_iris(src)
        self.assertEqual(repaired, expected)
        self.assertEqual(counts, {"[": 3, "]": 3, "\ufffd": 2})

    def test_skips_quoted_literals_escapes_multiline_and_comments(self):
        src = (
            "# comment <http://example.org/in-comment[0]\ufffd>\n"
            'AnnotationAssertion(rdfs:label :A "literal with <http://ex.org/a[1]> and \\"<http://ex.org/b[2]\ufffd>\\"")\n'
            'AnnotationAssertion(rdfs:comment :A "multi-line\n<http://ex.org/c[3]\ufffd>\nend")\n'
            'DataPropertyAssertion(:p :i "trailing-backslash\\\\"^^<http://ex.org/d[4]>)\n'
        )
        expected = (
            "# comment <http://example.org/in-comment[0]\ufffd>\n"
            'AnnotationAssertion(rdfs:label :A "literal with <http://ex.org/a[1]> and \\"<http://ex.org/b[2]\ufffd>\\"")\n'
            'AnnotationAssertion(rdfs:comment :A "multi-line\n<http://ex.org/c[3]\ufffd>\nend")\n'
            'DataPropertyAssertion(:p :i "trailing-backslash\\\\"^^<http://ex.org/d%5B4%5D>)\n'
        )
        repaired, counts = ore_dl.repair_invalid_iris(src)
        self.assertEqual(repaired, expected)
        self.assertEqual(counts, {"[": 1, "]": 1})

    def test_valid_iris_untouched(self):
        src = (
            "Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\n"
            "Ontology(<http://example.org/clean>\n"
            "  SubClassOf(<http://example.org/A> <http://example.org/B#C>)\n"
            ")\n"
        )
        repaired, counts = ore_dl.repair_invalid_iris(src)
        self.assertEqual(repaired, src)
        self.assertEqual(counts, {})

    def test_unclosed_angle_bracket_does_not_cross_token_boundaries(self):
        src = (
            "Ontology(<http://example.org/unclosed\n"
            '  AnnotationAssertion(rdfs:label :A "keep [0] > inside literal")\n'
            "  SubClassOf(<http://example.org/a[1]> <http://example.org/b>)\n"
            ")\n"
        )
        expected = (
            "Ontology(<http://example.org/unclosed\n"
            '  AnnotationAssertion(rdfs:label :A "keep [0] > inside literal")\n'
            "  SubClassOf(<http://example.org/a%5B1%5D> <http://example.org/b>)\n"
            ")\n"
        )
        repaired, counts = ore_dl.repair_invalid_iris(src)
        self.assertEqual(repaired, expected)
        self.assertEqual(counts, {"[": 1, "]": 1})


class ExtractTests(unittest.TestCase):
    def _make_fixture(self, tmpdir: str, files: dict[str, bytes]) -> tuple[str, str]:
        zip_path = os.path.join(tmpdir, "ore2015_sample.zip")
        with zipfile.ZipFile(zip_path, "w") as zf:
            for name, data in files.items():
                zf.writestr(f"pool_sample/files/{name}", data)
        listing_path = os.path.join(tmpdir, "list.tsv")
        with open(listing_path, "w", encoding="utf-8") as fh:
            fh.write("file\tset\n")
            for name in files:
                fh.write(f"{name}\tdev\n")
        return zip_path, listing_path

    def test_extract_repairs_and_writes_manifest(self):
        b_bad = (
            b"Ontology(<http://example.org/b>\n"
            b"  SubClassOf(<http://example.org/x[1]> <http://example.org/y>)\n"
            b")\n"
        )
        a_bad = (
            "Ontology(<http://example.org/a>\n"
            "  Declaration(Class(<http://example.org/bad\ufffdname>))\n"
            '  AnnotationAssertion(rdfs:label :A "keep \ufffd [0]")\n'
            ")\n"
        ).encode("utf-8")
        c_clean = (
            b"Ontology(<http://example.org/c>\n"
            b"  SubClassOf(<http://example.org/C1> <http://example.org/C2>)\n"
            b")\n"
        )

        with tempfile.TemporaryDirectory() as tmpdir:
            zip_path, listing_path = self._make_fixture(
                tmpdir,
                {
                    "ore_ont_9881.owl": b_bad,
                    "ore_ont_16542.owl": a_bad,
                    "ore_ont_0001.owl": c_clean,
                },
            )
            out_dir = os.path.join(tmpdir, "out")
            rc = ore_dl.main(["extract", zip_path, listing_path, out_dir])
            self.assertEqual(rc, 0)

            got_a = Path(out_dir, "ore_ont_16542.owl").read_bytes()
            got_b = Path(out_dir, "ore_ont_9881.owl").read_bytes()
            got_c = Path(out_dir, "ore_ont_0001.owl").read_bytes()

            self.assertIn(b"<http://example.org/bad%EF%BF%BDname>", got_a)
            self.assertIn('AnnotationAssertion(rdfs:label :A "keep \ufffd [0]")'.encode("utf-8"), got_a)
            self.assertIn(b"<http://example.org/x%5B1%5D>", got_b)
            self.assertEqual(got_c, c_clean)

            manifest_path = Path(out_dir, "iri-repairs.json")
            self.assertTrue(manifest_path.exists())
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(
                [entry["file"] for entry in manifest["repaired"]],
                ["ore_ont_16542.owl", "ore_ont_9881.owl"],
            )
            by_file = {entry["file"]: entry for entry in manifest["repaired"]}
            self.assertEqual(
                by_file["ore_ont_16542.owl"],
                {
                    "file": "ore_ont_16542.owl",
                    "original_sha256": hashlib.sha256(a_bad).hexdigest(),
                    "repaired_sha256": hashlib.sha256(got_a).hexdigest(),
                    "replacements": {"\ufffd": 1},
                },
            )
            self.assertEqual(
                by_file["ore_ont_9881.owl"],
                {
                    "file": "ore_ont_9881.owl",
                    "original_sha256": hashlib.sha256(b_bad).hexdigest(),
                    "repaired_sha256": hashlib.sha256(got_b).hexdigest(),
                    "replacements": {"[": 1, "]": 1},
                },
            )

    def test_extract_clean_corpus_writes_empty_manifest(self):
        clean = b"Ontology(<http://example.org/c> SubClassOf(<http://e/A> <http://e/B>))\n"
        with tempfile.TemporaryDirectory() as tmpdir:
            zip_path, listing_path = self._make_fixture(tmpdir, {"clean.owl": clean})
            out_dir = os.path.join(tmpdir, "out")
            rc = ore_dl.main(["extract", zip_path, listing_path, out_dir])
            self.assertEqual(rc, 0)
            self.assertEqual(Path(out_dir, "clean.owl").read_bytes(), clean)
            manifest = json.loads(Path(out_dir, "iri-repairs.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest, {"repaired": []})

    def test_extract_no_repair_iris_leaves_bytes_untouched(self):
        raw = b"Ontology(<http://example.org/b> SubClassOf(<http://e/x[1]> <http://e/y>))\n"
        with tempfile.TemporaryDirectory() as tmpdir:
            zip_path, listing_path = self._make_fixture(tmpdir, {"ore_ont_5753.owl": raw})
            out_dir = os.path.join(tmpdir, "raw")
            rc = ore_dl.main(["extract", "--no-repair-iris", zip_path, listing_path, out_dir])
            self.assertEqual(rc, 0)
            self.assertEqual(Path(out_dir, "ore_ont_5753.owl").read_bytes(), raw)
            self.assertFalse(Path(out_dir, "iri-repairs.json").exists())

            # Re-running with default repair over an existing raw directory repairs the file.
            rc2 = ore_dl.main(["extract", zip_path, listing_path, out_dir])
            self.assertEqual(rc2, 0)
            repaired = Path(out_dir, "ore_ont_5753.owl").read_bytes()
            self.assertIn(b"<http://e/x%5B1%5D>", repaired)
            manifest = json.loads(Path(out_dir, "iri-repairs.json").read_text(encoding="utf-8"))
            self.assertEqual(len(manifest["repaired"]), 1)
            self.assertEqual(manifest["repaired"][0]["file"], "ore_ont_5753.owl")

            # Re-running with --no-repair-iris restores raw bytes and removes stale manifest.
            rc3 = ore_dl.main(["extract", "--no-repair-iris", zip_path, listing_path, out_dir])
            self.assertEqual(rc3, 0)
            self.assertEqual(Path(out_dir, "ore_ont_5753.owl").read_bytes(), raw)
            self.assertFalse(Path(out_dir, "iri-repairs.json").exists())

    def test_extract_preserves_non_utf8_bytes_outside_iris(self):
        raw = (
            b"Ontology(<http://example.org/a[1]>\n"
            b'  AnnotationAssertion(rdfs:label :A "latin1 \xfc literal")\n'
            b"  # raw comment \xff byte\n"
            b")\n"
        )
        with tempfile.TemporaryDirectory() as tmpdir:
            zip_path, listing_path = self._make_fixture(tmpdir, {"mixed.owl": raw})
            out_dir = os.path.join(tmpdir, "out")
            rc = ore_dl.main(["extract", zip_path, listing_path, out_dir])
            self.assertEqual(rc, 0)
            got = Path(out_dir, "mixed.owl").read_bytes()
            self.assertIn(b"<http://example.org/a%5B1%5D>", got)
            self.assertIn(b'"latin1 \xfc literal"', got)
            self.assertIn(b"# raw comment \xff byte", got)


if __name__ == "__main__":
    unittest.main()

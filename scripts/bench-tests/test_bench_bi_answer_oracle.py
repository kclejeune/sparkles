"""Data-backed score and cutoff checks must accept valid differences and reject wrong rows."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import copy
from fractions import Fraction
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SCRIPT = Path(__file__).parents[1] / "bench-bsbm" / "bi-answer-oracle.py"
spec = importlib.util.spec_from_file_location("bi_answer_oracle", SCRIPT)
oracle = importlib.util.module_from_spec(spec)
spec.loader.exec_module(oracle)
V = "http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/"
XSD = "http://www.w3.org/2001/XMLSchema#"
PRODUCER = b"<urn:producer>"


def score_answer(value, datatype="float", people=("alice",)):
    return {"head": {"vars": ["reviewer", "reviewerAvgScore"]}, "results": {"bindings": [
        {"reviewer": {"type": "uri", "value": "urn:" + person},
         "reviewerAvgScore": {"type": "literal", "datatype": XSD + datatype, "value": str(value)}}
        for person in people]}}


def products_answer(products):
    return {"head": {"vars": ["product"]}, "results": {"bindings": [
        {"product": {"type": "uri", "value": "urn:" + p}} for p in products]}}


class ScoreTests(unittest.TestCase):
    def data(self):
        # Alice's28/3mean passes HAVING. Bob's1mean does not. Equal ratings on
        # different predicates are two UNION rows; repeated source triples are one.
        lines = [f'<urn:p> <{V}producer> <urn:producer> .']
        for r, person, values in [("a", "alice", [9, 9, 10]), ("b", "bob", [1, 1, 1]), ("c", "bob", [1, 1, 1])]:
            lines += [f'<urn:{r}> <{V}reviewFor> <urn:p> .',
                      f'<urn:{r}> <http://purl.org/stuff/rev#reviewer> <urn:{person}> .']
            lines += [f'<urn:{r}> <{V}rating{i}> "{v}"^^<{XSD}integer> .' for i, v in enumerate(values, 1)]
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "data.nt"
            path.write_text("\n".join([*reversed(lines), lines[-1]]) + "\n")
            return oracle.inputs(path, {"q": ("q6", {"producer": PRODUCER})})

    def test_float_double_and_decimal_are_equivalent_inside_data_bounds(self):
        expected = oracle.q6_rows(self.data(), PRODUCER)
        self.assertEqual(expected[1], {b"<urn:alice>"})
        for datatype, value in [("float", float(oracle.binary32(Fraction(28, 3)))),
                                ("double", 28 / 3), ("decimal", "9.333333333333333333333333333")]:
            self.assertEqual(oracle.check_q6(expected, score_answer(value, datatype)), [])

    def test_wrong_score_missing_duplicate_and_ineligible_people_are_rejected(self):
        expected = oracle.q6_rows(self.data(), PRODUCER)
        for answer in [score_answer(10), score_answer(28 / 3, people=()),
                       score_answer(28 / 3, people=("alice", "alice")),
                       score_answer(28 / 3, people=("alice", "bob")),
                       score_answer(28 / 3, datatype="string"), score_answer("NaN")]:
            self.assertTrue(oracle.check_q6(expected, answer), answer)

    def test_identical_rating_values_on_distinct_union_arms_are_not_deduplicated(self):
        data = self.data()
        expected = oracle.q6_rows(data, PRODUCER)
        low, high = expected[0][b"<urn:alice>"]
        self.assertLessEqual(low, Fraction(28, 3))
        self.assertGreaterEqual(high, Fraction(28, 3))
        self.assertFalse(low <= Fraction(19, 2) <= high)


class CutoffTests(unittest.TestCase):
    def data(self):
        t = b"<urn:type>"
        counts = {b"<urn:A>": 3, b"<urn:B>": 2, b"<urn:C>": 2, b"<urn:D>": 2, b"<urn:E>": 1}
        data = {"members": {t: set(counts)}, "counts": counts,
                "excluded": {b"<urn:US>": {b"<urn:D>"}, b"<urn:JP>": {b"<urn:A>"}}}
        return data, {"type": t, "country": b"<urn:US>", "limit": 3}

    def test_valid_different_row_counts_at_tied_inner_limit(self):
        data, spec = self.data()
        expected = oracle.q7_rows(data, spec)
        self.assertEqual((len(expected["mandatory"]) + expected["low"],
                          len(expected["mandatory"]) + expected["high"]), (2, 3))
        for products in [("A", "B"), ("A", "C"), ("A", "B", "C")]:
            self.assertEqual(oracle.check_q7(expected, products_answer(products)), [])

    def test_omitted_mandatory_below_cutoff_repeats_and_impossible_hidden_slots_fail(self):
        data, spec = self.data()
        expected = oracle.q7_rows(data, spec)
        for products in [("B", "C"), ("A", "E"), ("A", "B", "B"), ("A",), ("A", "D")]:
            self.assertTrue(oracle.check_q7(expected, products_answer(products)), products)

    def test_country_is_taken_from_each_instance(self):
        data, spec = self.data()
        us = oracle.q7_rows(data, spec)
        jp = oracle.q7_rows(data, {**spec, "country": b"<urn:JP>"})
        self.assertIn(b"<urn:A>", us["mandatory"])
        self.assertNotIn(b"<urn:A>", jp["mandatory"])
        text = "SELECT <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/ProductType8> " \
               "<http://downlode.org/rdf/iso-3166/countries#JP> LIMIT 1000"
        self.assertTrue(oracle.parameters(text, "q7", check_shape=False)["country"].endswith(b"#JP>"))

    def test_changed_query_shape_is_refused(self):
        with self.assertRaisesRegex(ValueError, "unsupported"):
            oracle.parameters("SELECT ?product WHERE {} LIMIT 1000", "q7")
        original = "SELECT ?product WHERE {} LIMIT 1000"
        self.assertEqual(oracle.query_shape(original), oracle.query_shape(original.replace("1000", "5")))
        self.assertNotEqual(oracle.query_shape(original), oracle.query_shape(original.replace("?product", "?vendor")))

    def test_fewer_than_limit_means_every_surviving_product_is_mandatory(self):
        data, spec = self.data()
        expected = oracle.q7_rows(data, {**spec, "limit": 1000})
        self.assertEqual(expected["mandatory"], data["members"][spec["type"]] - data["excluded"][spec["country"]])
        self.assertTrue(oracle.check_q7(expected, products_answer(("A", "B", "C"))))


class CaptureTests(unittest.TestCase):
    def run_cli(self, bodies):
        from unittest.mock import patch
        query = '''SELECT ?product WHERE { ?product a <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/ProductType1> .
        ?vendor <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/country> <http://downlode.org/rdf/iso-3166/countries#US> . } LIMIT 2'''
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "queries").mkdir()
            (root / "raw").mkdir()
            (root / "queries/bi-q7-1.rq").write_text(query)
            (root / "data.nt").write_text('')
            for engine, body in bodies.items():
                (root / f"raw/bi-q7-1.{engine}.json").write_text(body)
            out = root / "validation.json"
            argv = [str(SCRIPT), str(root / "data.nt"), str(root / "queries"), str(root / "raw"), "--json", str(out)]
            with patch("sys.argv", argv), patch.dict(oracle.QUERY_SHAPES, q7=oracle.query_shape(query)):
                oracle.main()
            return json.loads(out.read_text())

    def test_case_sensitive_terms_have_distinct_shape_signatures(self):
        query = 'SELECT ?product WHERE { ?product <urn:vocabulary/p> "Yes" }'
        self.assertNotEqual(oracle.query_shape(query), oracle.query_shape(query.replace('vocabulary', 'Vocabulary')))
        self.assertNotEqual(oracle.query_shape(query), oracle.query_shape(query.replace('?product', '?Product')))
        self.assertNotEqual(oracle.query_shape(query), oracle.query_shape(query.replace('"Yes"', '"yes"')))

    def test_timeout_only_capture_set_does_not_abort_the_suite(self):
        receipt = self.run_cli({})
        self.assertEqual(receipt["version"], 1)
        self.assertEqual(receipt["queries"], {"bi-q7-1": {}})

    def test_bad_capture_is_isolated_from_valid_peers(self):
        valid = json.dumps(products_answer(()))
        for body in ['{invalid', '{}', '{"head":{"vars":["product"]},"results":{"bindings":[null]}}',
                     '{"head":{"vars":{"product":true}},"results":{"bindings":[{"product":{"type":"literal","datatype":"http://www.w3.org/2001/XMLSchema#double","value":"1e1000000"}}]}}']:
            receipt = self.run_cli({"valid": valid, "broken": body})
            self.assertEqual(receipt["queries"]["bi-q7-1"]["valid"]["status"], "ok")
            broken = receipt["queries"]["bi-q7-1"]["broken"]
            self.assertEqual(broken["status"], "capture-error")
            self.assertNotIn("fingerprint", broken)

    def test_fingerprintable_invalid_select_shape_reaches_recording(self):
        module = importlib.util.spec_from_file_location("record", SCRIPT.parents[1] / "bench-record.py")
        record = importlib.util.module_from_spec(module)
        module.loader.exec_module(record)
        receipt = self.run_cli({"broken": '{"head":{},"results":{"bindings":[]}}',
                                "valid": json.dumps(products_answer(()))})
        verdicts = receipt["queries"]["bi-q7-1"]
        self.assertEqual(verdicts["broken"]["status"], "disagrees")
        answers = {"bi-q7-1": {engine: {**v["fingerprint"], "query_sha256": v["query_sha256"]}
                                  for engine, v in verdicts.items()}}
        checked = record.fingerprints(answers, receipt, [receipt["source_sha256"]])
        self.assertEqual(record.status_of([0], [.01], checked["bi-q7-1", "broken"]), "wrong-answer")
        self.assertEqual(record.status_of([0], [.01], checked["bi-q7-1", "valid"]), "ok")

    def test_bi_q4_and_bi_q5_float_oracles_emit_v1_bound_verdicts_and_isolate_bad_captures(self):
        import struct
        I = "http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/"
        f32 = lambda x: struct.unpack("<f", struct.pack("<f", x))[0]
        prices = {"o1": "16777216.00", "o2": "1.00", "o3": "1.00", "o4": "3.50", "o5": "7.25", "o6": "100.10"}
        offers = {"o1": "p1", "o2": "p1", "o3": "p2", "o4": "p2", "o5": "p3", "o6": "p3"}
        features = {"p1": ["f1"], "p2": ["f1", "f2"], "p3": ["f2"]}
        lines = []
        for p, feats in features.items():
            lines.append(f"<{I}{p}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{I}ProductType1> .")
            for f in feats:
                lines.append(f"<{I}{p}> <{V}productFeature> <{I}{f}> .")
        for o, p in offers.items():
            lines.append(f"<{I}{o}> <{V}product> <{I}{p}> .")
            lines.append(f'<{I}{o}> <{V}price> "{prices[o]}"^^<{V}USD> .')
        lines.append(f"<{I}r1> <{V}reviewFor> <{I}p1> .")
        lines.append(f"<{I}r1> <http://purl.org/stuff/rev#reviewer> <{I}u1> .")
        lines.append(f"<{I}u1> <{V}country> <http://downlode.org/rdf/iso-3166/countries#US> .")

        def mean(xs, acc):
            s = 0.0
            for x in xs:
                s = acc(s + f32(float(x)))
            return acc(s / len(xs))

        def make_q4(acc, rev=False):
            rows = []
            for feat in ("f1", "f2"):
                w = [prices[o] for o, p in offers.items() if feat in features[p]]
                wo = [prices[o] for o, p in offers.items() if feat not in features[p]]
                if rev:
                    w, wo = list(reversed(w)), list(reversed(wo))
                rows.append((acc(mean(w, acc) / mean(wo, acc)), feat))
            rows.sort(key=lambda t: (-t[0], t[1]))
            return {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
                {"feature": {"type": "uri", "value": I + f},
                 "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": repr(r)}}
                for r, f in rows]}}

        good_q5 = {"head": {"vars": ["country", "product", "nrOfReviews", "avgPrice"]}, "results": {"bindings": [{
            "country": {"type": "uri", "value": "http://downlode.org/rdf/iso-3166/countries#US"},
            "product": {"type": "uri", "value": I + "p1"},
            "nrOfReviews": {"type": "literal", "datatype": XSD + "integer", "value": "1"},
            "avgPrice": {"type": "literal", "datatype": XSD + "float", "value": repr(mean([prices["o1"], prices["o2"]], f32))}}]}}
        bad_q5 = copy.deepcopy(good_q5)
        bad_q5["results"]["bindings"][0]["avgPrice"]["value"] = "NaN"

        q4_rq = (Path(__file__).resolve().parents[2]
                 / "docs/benchmarks/bsbm/runs/2026-10-25-error-recovery-forge/diagnostics"
                 / "bi-diagnostic-20261025T190001Z/query.rq").read_text().replace("ProductType3", "ProductType1")
        q5_rq = (
            "  prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/>\n"
            "  prefix bsbm-inst: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/>\n"
            "  prefix rev: <http://purl.org/stuff/rev#>\n"
            "  prefix xsd: <http://www.w3.org/2001/XMLSchema#>\n\n"
            "  Select ?country ?product ?nrOfReviews ?avgPrice\n"
            "  {\n"
            "    { Select ?country (max(?nrOfReviews) As ?maxReviews)\n"
            "      {\n"
            "        { Select ?country ?product (count(?review) As ?nrOfReviews)\n"
            "          {\n"
            f"            ?product a <{I}ProductType1> .\n"
            "            ?review bsbm:reviewFor ?product ;\n"
            "                    rev:reviewer ?reviewer .\n"
            "            ?reviewer bsbm:country ?country .\n"
            "          }\n"
            "          Group By ?country ?product\n"
            "        }\n"
            "      }\n"
            "      Group By ?country\n"
            "    }\n"
            "    { Select ?country ?product (avg(xsd:float(xsd:string(?price))) As ?avgPrice)\n"
            "      {\n"
            f"        ?product a <{I}ProductType1> .\n"
            "        ?offer bsbm:product ?product .\n"
            "        ?offer bsbm:price ?price .\n"
            "      }\n"
            "      Group By ?country ?product\n"
            "    }\n"
            "    { Select ?country ?product (count(?review) As ?nrOfReviews)\n"
            "      {\n"
            f"        ?product a <{I}ProductType1> .\n"
            "        ?review bsbm:reviewFor ?product .\n"
            "        ?review rev:reviewer ?reviewer .\n"
            "        ?reviewer bsbm:country ?country .\n"
            "      }\n"
            "      Group By ?country ?product\n"
            "    }\n"
            "    FILTER(?nrOfReviews=?maxReviews)\n"
            "  }\n"
            "  Order By desc(?nrOfReviews) ?country ?product\n"
        )
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "queries").mkdir()
            (root / "raw").mkdir()
            (root / "data.nt").write_text("\n".join(lines) + "\n")
            (root / "queries/bi-q4-1.rq").write_text(q4_rq)
            (root / "queries/bi-q5-1.rq").write_text(q5_rq)
            (root / "raw/bi-q4-1.sparkles.json").write_text(json.dumps(make_q4(f32, rev=False)))
            (root / "raw/bi-q4-1.jena.json").write_text(json.dumps(make_q4(f32, rev=True)))
            (root / "raw/bi-q4-1.broken.json").write_text("{corrupt")
            (root / "raw/bi-q5-1.sparkles.json").write_text(json.dumps(good_q5))
            (root / "raw/bi-q5-1.bad.json").write_text(json.dumps(bad_q5))
            out = root / "answer-validation.json"
            argv = [str(SCRIPT), str(root / "data.nt"), str(root / "queries"), str(root / "raw"), "--json", str(out)]
            with patch("sys.argv", argv):
                oracle.main()
            receipt = json.loads(out.read_text())
        self.assertEqual(receipt["queries"]["bi-q4-1"]["sparkles"]["status"], "ok")
        self.assertEqual(receipt["queries"]["bi-q4-1"]["jena"]["status"], "ok")
        self.assertEqual(receipt["queries"]["bi-q4-1"]["sparkles"]["policy"], "binary32-price-ratio-equivalence")
        self.assertEqual(receipt["queries"]["bi-q4-1"]["broken"]["status"], "capture-error")
        self.assertEqual(receipt["queries"]["bi-q5-1"]["sparkles"]["status"], "ok")
        self.assertEqual(receipt["queries"]["bi-q5-1"]["sparkles"]["policy"], "binary32-avg-price-equivalence")
        self.assertEqual(receipt["queries"]["bi-q5-1"]["bad"]["status"], "disagrees")
        module = importlib.util.spec_from_file_location("record", SCRIPT.parents[1] / "bench-record.py")
        record = importlib.util.module_from_spec(module)
        module.loader.exec_module(record)
        answers = {
            "bi-q4-1": {e: {**v["fingerprint"], "query_sha256": v["query_sha256"]}
                        for e, v in receipt["queries"]["bi-q4-1"].items() if "fingerprint" in v},
            "bi-q5-1": {e: {**v["fingerprint"], "query_sha256": v["query_sha256"]}
                        for e, v in receipt["queries"]["bi-q5-1"].items() if "fingerprint" in v},
        }
        checked = record.fingerprints(answers, receipt, [receipt["source_sha256"]])
        self.assertTrue(checked["bi-q4-1", "sparkles"]["agrees"])
        self.assertTrue(checked["bi-q4-1", "jena"]["agrees"])
        self.assertTrue(checked["bi-q5-1", "sparkles"]["agrees"])
        self.assertFalse(checked["bi-q5-1", "bad"]["agrees"])
        self.assertEqual(record.status_of([0], [.01], checked["bi-q5-1", "bad"]), "wrong-answer")
        self.assertIn("order", receipt["queries"]["bi-q4-1"]["sparkles"]["fingerprint"])
        self.assertIn("order", receipt["queries"]["bi-q5-1"]["sparkles"]["fingerprint"])

    def test_bi_q4_and_q5_enforce_exact_order_and_reject_malformed_terms_and_altered_shapes(self):
        I = "http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/"
        # q4 tied ratio 1.0 must sort ascending by ?feature IRI
        expected_q4 = ({b"<urn:a>": (Fraction(1), Fraction(1, 1000)),
                        b"<urn:b>": (Fraction(1), Fraction(1, 1000))}, [b"<urn:a>", b"<urn:b>"], 10)
        good_q4 = {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
            {"feature": {"type": "uri", "value": "urn:a"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.0"}},
            {"feature": {"type": "uri", "value": "urn:b"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.0"}},
        ]}}
        reversed_tie_q4 = copy.deepcopy(good_q4)
        reversed_tie_q4["results"]["bindings"].reverse()
        self.assertEqual(oracle.check_q4(expected_q4, good_q4), [])
        self.assertTrue(oracle.check_q4(expected_q4, reversed_tie_q4))

        # q4 returned ratios out of descending order even when source intervals overlap
        overlapping = ({b"<urn:a>": (Fraction(1001, 1000), Fraction(1, 100)),
                        b"<urn:b>": (Fraction(1000, 1000), Fraction(1, 100))}, [b"<urn:a>", b"<urn:b>"], 10)
        asc_values_q4 = {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
            {"feature": {"type": "uri", "value": "urn:b"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.000"}},
            {"feature": {"type": "uri", "value": "urn:a"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.001"}},
        ]}}
        self.assertTrue(oracle.check_q4(overlapping, asc_values_q4))

        # q5 must enforce DESC(?nrOfReviews) ASC(?country) ASC(?product)
        expected_q5 = {
            (b"<urn:c1>", b"<urn:p1>"): (5, Fraction(1, 2), Fraction(1, 1000)),
            (b"<urn:c2>", b"<urn:p2>"): (2, Fraction(1, 2), Fraction(1, 1000)),
        }
        good_q5 = {"head": {"vars": ["country", "product", "nrOfReviews", "avgPrice"]}, "results": {"bindings": [
            {"country": {"type": "uri", "value": "urn:c1"}, "product": {"type": "uri", "value": "urn:p1"},
             "nrOfReviews": {"type": "literal", "datatype": XSD + "integer", "value": "5"},
             "avgPrice": {"type": "literal", "datatype": XSD + "float", "value": "0.5"}},
            {"country": {"type": "uri", "value": "urn:c2"}, "product": {"type": "uri", "value": "urn:p2"},
             "nrOfReviews": {"type": "literal", "datatype": XSD + "integer", "value": "2"},
             "avgPrice": {"type": "literal", "datatype": XSD + "float", "value": "0.5"}},
        ]}}
        reversed_q5 = copy.deepcopy(good_q5)
        reversed_q5["results"]["bindings"].reverse()
        self.assertEqual(oracle.check_q5(expected_q5, good_q5), [])
        self.assertTrue(oracle.check_q5(expected_q5, reversed_q5))

        # Malformed bindings: blank node nrOfReviews, rational slash "1/2", huge finite exponent
        bnode_q5 = copy.deepcopy(good_q5)
        bnode_q5["results"]["bindings"][0]["nrOfReviews"] = {"type": "bnode", "value": "5"}
        self.assertTrue(oracle.check_q5(expected_q5, bnode_q5))
        slash_q5 = copy.deepcopy(good_q5)
        slash_q5["results"]["bindings"][0]["avgPrice"]["value"] = "1/2"
        self.assertTrue(oracle.check_q5(expected_q5, slash_q5))
        huge_q5 = copy.deepcopy(good_q5)
        huge_q5["results"]["bindings"][0]["avgPrice"]["value"] = "1e1000000"
        self.assertTrue(oracle.check_q5(expected_q5, huge_q5))

        # q4 typed float tie with distinct lexical forms ("1.00000001"^^xsd:float == "1.0"^^xsd:float)
        float_tie_reversed = {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
            {"feature": {"type": "uri", "value": "urn:b"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.00000001"}},
            {"feature": {"type": "uri", "value": "urn:a"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.0"}},
        ]}}
        self.assertTrue(oracle.check_q4(expected_q4, float_tie_reversed))

        # q4 binary32 single rounding: "1.000000059604644775390625000001"^^xsd:float rounds directly to 8388609/8388608 (> 1.0)
        above_mid = "1.000000059604644775390625000001"
        self.assertEqual(oracle.parse_xsd_number({"type": "literal", "datatype": XSD + "float", "value": above_mid}),
                         Fraction(8388609, 8388608))
        valid_desc_mid = {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
            {"feature": {"type": "uri", "value": "urn:b"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": above_mid}},
            {"feature": {"type": "uri", "value": "urn:a"},
             "priceRatio": {"type": "literal", "datatype": XSD + "float", "value": "1.0"}},
        ]}}
        invalid_asc_mid = copy.deepcopy(valid_desc_mid)
        invalid_asc_mid["results"]["bindings"].reverse()
        self.assertEqual(oracle.check_q4(expected_q4, valid_desc_mid), [])
        self.assertTrue(oracle.check_q4(expected_q4, invalid_asc_mid))

        # q5 integer datatype value-space bounds (e.g. "1"^^xsd:negativeInteger must be rejected)
        neg_int_q5 = copy.deepcopy(good_q5)
        neg_int_q5["results"]["bindings"][0]["nrOfReviews"] = {
            "type": "literal", "datatype": XSD + "negativeInteger", "value": "5"}
        self.assertTrue(oracle.check_q5(expected_q5, neg_int_q5))
        out_of_range_byte = copy.deepcopy(good_q5)
        out_of_range_byte["results"]["bindings"][0]["nrOfReviews"] = {
            "type": "literal", "datatype": XSD + "byte", "value": "200"}
        self.assertTrue(oracle.check_q5(expected_q5, out_of_range_byte))

        # Zero-padded valid integer lexicals exceeding 512 total chars must still be accepted
        for dt in (XSD + "integer", XSD + "int"):
            self.assertEqual(
                oracle.parse_xsd_int({"type": "literal", "datatype": dt, "value": "0" * 512 + "1"}),
                1,
            )
            padded_q5 = copy.deepcopy(good_q5)
            padded_q5["results"]["bindings"][0]["nrOfReviews"] = {
                "type": "literal", "datatype": dt, "value": "0" * 512 + "5"}
            self.assertEqual(oracle.check_q5(expected_q5, padded_q5), [])
        self.assertIsNone(
            oracle.parse_xsd_int({"type": "literal", "datatype": XSD + "integer", "value": "1" + "0" * 512})
        )

        # xsd:decimal must reject float scientific notation ("1e0"^^xsd:decimal)
        sci_decimal_q4 = {"head": {"vars": ["feature", "priceRatio"]}, "results": {"bindings": [
            {"feature": {"type": "uri", "value": "urn:a"},
             "priceRatio": {"type": "literal", "datatype": XSD + "decimal", "value": "1e0"}},
            {"feature": {"type": "uri", "value": "urn:b"},
             "priceRatio": {"type": "literal", "datatype": XSD + "decimal", "value": "1.0"}},
        ]}}
        self.assertTrue(oracle.check_q4(expected_q4, sci_decimal_q4))

        # Altered q4 and q5 query shapes (including wrong namespace or variable case) must be rejected
        q4_real = (Path(__file__).resolve().parents[2]
                   / "docs/benchmarks/bsbm/runs/2026-10-25-error-recovery-forge/diagnostics"
                   / "bi-diagnostic-20261025T190001Z/query.rq").read_text()
        with self.assertRaisesRegex(ValueError, "unsupported"):
            oracle.parameters(q4_real.replace("FILTER NOT EXISTS", "FILTER EXISTS"), "q4")
        q5_real = (
            "  prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/>\n"
            "  prefix bsbm-inst: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/>\n"
            "  prefix rev: <http://purl.org/stuff/rev#>\n"
            "  prefix xsd: <http://www.w3.org/2001/XMLSchema#>\n\n"
            "  Select ?country ?product ?nrOfReviews ?avgPrice\n"
            "  {\n"
            "    { Select ?country (max(?nrOfReviews) As ?maxReviews)\n"
            "      {\n"
            "        { Select ?country ?product (count(?review) As ?nrOfReviews)\n"
            "          {\n"
            f"            ?product a <{I}ProductType487> .\n"
            "            ?review bsbm:reviewFor ?product ;\n"
            "                    rev:reviewer ?reviewer .\n"
            "            ?reviewer bsbm:country ?country .\n"
            "          }\n"
            "          Group By ?country ?product\n"
            "        }\n"
            "      }\n"
            "      Group By ?country\n"
            "    }\n"
            "    { Select ?country ?product (avg(xsd:float(xsd:string(?price))) As ?avgPrice)\n"
            "      {\n"
            f"        ?product a <{I}ProductType487> .\n"
            "        ?offer bsbm:product ?product .\n"
            "        ?offer bsbm:price ?price .\n"
            "      }\n"
            "      Group By ?country ?product\n"
            "    }\n"
            "    { Select ?country ?product (count(?review) As ?nrOfReviews)\n"
            "      {\n"
            f"        ?product a <{I}ProductType487> .\n"
            "        ?review bsbm:reviewFor ?product .\n"
            "        ?review rev:reviewer ?reviewer .\n"
            "        ?reviewer bsbm:country ?country .\n"
            "      }\n"
            "      Group By ?country ?product\n"
            "    }\n"
            "    FILTER(?nrOfReviews=?maxReviews)\n"
            "  }\n"
            "  Order By desc(?nrOfReviews) ?country ?product\n"
        )
        self.assertEqual(oracle.parameters(q5_real, "q5")["type"], f"<{I}ProductType487>".encode())
        for bad_q5 in (
            q5_real.replace(f"<{V}>", "<urn:wrong:>"),
            q5_real.replace("?reviewer bsbm:country ?country .", "?reviewer bsbm:country ?Country .", 1),
            q5_real.replace("Order By desc(?nrOfReviews) ?country ?product", "Order By ?nrOfReviews ?country ?product"),
            q5_real.replace(f"<{I}ProductType487>", f"<{I}dataFromProducer1/Producer1>", 1),
            q5_real.replace(f"<{I}ProductType487>", "<PARAM>", 1),
            q5_real.replace(f"<{I}ProductType487>", "<PARAM:PRODUCT_TYPE>", 1),
            q5_real.replace(f"<{I}ProductType487>", f"<{I}ProductType999>", 1),
            f"SELECT ?country ?product ?nrOfReviews ?avgPrice {{ ?p a <{I}ProductType1> ; <{V}reviewFor> ?r ; <{V}price> ?price }}",
        ):
            with self.subTest(bad_q5=bad_q5[:80]), self.assertRaisesRegex(ValueError, "unsupported"):
                oracle.parameters(bad_q5, "q5")

        # q7 must reject swapping ProductType and Country IRIs across their slots
        q7_real = (
            "  prefix bsbm: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/vocabulary/>\n"
            "  prefix bsbm-inst: <http://www4.wiwiss.fu-berlin.de/bizer/bsbm/v01/instances/>\n"
            "  prefix xsd: <http://www.w3.org/2001/XMLSchema#>\n\n"
            "  Select ?product\n"
            "  {\n"
            "    { Select ?product\n"
            "      {\n"
            "        { Select ?product (count(?offer) As ?offerCount)\n"
            "          {\n"
            f"            ?product a <{I}ProductType1> .\n"
            "            ?offer bsbm:product ?product .\n"
            "          }\n"
            "          Group By ?product\n"
            "        }\n"
            "      }\n"
            "      Order By desc(?offerCount)\n"
            "      Limit 1000\n"
            "    }\n"
            "    FILTER NOT EXISTS\n"
            "    {\n"
            "      ?offer bsbm:product ?product .\n"
            "      ?offer bsbm:vendor ?vendor .\n"
            "      ?vendor bsbm:country ?country .\n"
            "      FILTER(?country=<http://downlode.org/rdf/iso-3166/countries#US>)\n"
            "    }\n"
            "  }\n"
        )
        self.assertEqual(oracle.parameters(q7_real, "q7"), {
            "type": f"<{I}ProductType1>".encode(),
            "country": b"<http://downlode.org/rdf/iso-3166/countries#US>",
            "limit": 1000,
        })
        q7_swapped = (
            q7_real
            .replace(f"<{I}ProductType1>", "__SWAP_PT__")
            .replace("<http://downlode.org/rdf/iso-3166/countries#US>", f"<{I}ProductType1>")
            .replace("__SWAP_PT__", "<http://downlode.org/rdf/iso-3166/countries#US>")
        )
        with self.assertRaisesRegex(ValueError, "unsupported"):
            oracle.parameters(q7_swapped, "q7")


if __name__ == "__main__":
    unittest.main()

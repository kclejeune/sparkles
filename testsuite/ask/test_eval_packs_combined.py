"""Offline checks for the six Ask domains sharing one dataset."""

import json
import runpy
import subprocess
import tempfile
import unittest
from collections import Counter
from pathlib import Path

if __package__:
    from . import test_eval_packs_domains as domains
    from . import test_eval_packs_memory as memory
else:
    import test_eval_packs_domains as domains
    import test_eval_packs_memory as memory

HERE = Path(__file__).resolve().parent
PACK = HERE / "packs/multi-domain-combined.json"
SOURCES = (*memory.PACKS, *domains.DOMAINS)
evaluation = memory.evaluation


class CombinedPack(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sparkles = memory.binary()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        config = self.root / "models.json"
        config.write_text(
            '{"models":{"providers":{"offline":{"models":{"unused":{}}}}}}'
        )
        self.args = evaluation.parse_args(
            [
                "--sparkles",
                str(self.sparkles),
                "--set",
                str(PACK),
                "--model-config",
                str(config),
                "--out",
                str(self.root),
            ]
        )
        self.pack = evaluation.load_questions(self.args)
        self.runner = evaluation.Runner(self.args, self.pack)

    def test_questions(self):
        expected = []
        for name in SOURCES:
            data = json.loads(PACK.with_name(name + ".json").read_text())["data"]
            expected.extend(data if isinstance(data, list) else [data])
        self.assertEqual(self.pack["data"], [*expected, "multi-domain-bridges.trig"])
        self.assertLessEqual(
            set(evaluation.prefix_header({}).splitlines()),
            set(self.runner.header.splitlines()),
        )
        questions = self.pack["questions"]
        self.assertEqual(len({q["id"] for q in questions}), len(questions))
        self.assertEqual(
            Counter((q["kind"], q["category"]) for q in questions),
            {
                **{("answerable", "recall-" + name): 4 for name in SOURCES},
                ("answerable", "cross-domain-join"): 12,
                ("clarify", "cross-domain-homonym"): 4,
                ("unanswerable", "cross-domain-missing"): 4,
            },
        )
        for q in questions:
            with self.subTest(question=q["id"]):
                self.assertTrue(q["question"].strip())
                if q["kind"] != "answerable":
                    self.assertNotIn("gold", q)
                    self.assertNotIn("complexity", q)
                    continue
                self.assertIs(type(q["complexity"]), int)
                # The agent checker also handles !BOUND inside a date disjunction.
                if q["category"].startswith("recall-agent-"):
                    score = memory.complexity(q["gold"])
                else:
                    algebra = subprocess.check_output(
                        [
                            self.sparkles,
                            "qparse",
                            "--print",
                            "algebra",
                            self.runner.header + q["gold"],
                        ],
                        env=evaluation.leaf_environment(),
                        text=True,
                        timeout=30,
                    )
                    score = domains.complexity(algebra)
                self.assertEqual(q["complexity"], score)

    def test_gold(self):
        # Each query loads all nine --data arguments into a fresh in-memory
        # dataset. Bypass the gold cache for the second execution.
        for q in self.pack["questions"]:
            if q["kind"] != "answerable":
                continue
            with self.subTest(question=q["id"]):
                first = self.runner.gold(q)
                self.assertEqual(self.runner.last_record["returncode"], 0)
                self.assertTrue(first.variables)
                self.assertTrue(first.rows)
                again, record = self.runner.query(q["gold"])
                self.assertEqual(record["returncode"], 0)
                self.assertEqual(first.variables, again.variables)
                self.assertEqual(first.rows, again.rows)

        # Glint reaches Checkout through store 1.9.0 beneath basket.
        # A direct dependency check would miss this ADR.
        context = self.pack["prefixes"]["c"]
        self.assertEqual(
            self.runner.gold_cache["combined-campaign-adr"].rows,
            {(("uri", context + "adr-31"), ("uri", context + "maya"))},
        )
        # The internet-facing filter excludes the internal hosts of Reports.
        threat = self.pack["prefixes"]["threat"]
        self.assertEqual(
            {
                row[1][1]
                for row in self.runner.gold_cache["combined-asset-postmortem"].rows
            },
            {threat + "Portal", threat + "Mirror"},
        )

    def test_original_answers(self):
        # Retain each source's own bindings for g: and res: on both sides.
        for name in SOURCES:
            source = json.loads(PACK.with_name(name + ".json").read_text())
            alone = evaluation.Runner(self.args, source, self.root / name)
            together = evaluation.Runner(
                self.args,
                dict(source, data=self.pack["data"]),
                self.root / (name + "-all"),
            )
            for runner in (alone, together):
                runner.out.mkdir()
            for q in source["questions"]:
                if q["kind"] == "answerable":
                    with self.subTest(question=q["id"]):
                        self.assertEqual(alone.gold(q), together.gold(q))

    def test_graph_scope(self):
        for pattern in (
            "?cve bridge:affectsRelease ?release",
            '?s rdfs:label "Atlas"',
            "ex:svc-billing-api ops:onCallTeam ?team",
            "?campaign cti:active true",
            "?adr c:appliesTo c:edge",
        ):
            with self.subTest(pattern=pattern):
                self.assertFalse(self.runner.query("ASK { " + pattern + " }")[0])
                self.assertTrue(
                    self.runner.query("ASK { GRAPH ?g { " + pattern + " } }")[0]
                )

    def test_homonyms(self):
        readings = {
            "atlas-owner": (
                "Atlas",
                "si:owner",
                "GRAPH eng:directory { ?s c:owner ?value }",
            ),
            "atlas-repo": (
                "Atlas",
                "si:repository",
                "GRAPH eng:directory { ?s c:repo ?value }",
            ),
            "meridian-dependencies": (
                "Meridian",
                "si:dependsOn",
                "GRAPH eng:directory { ?s c:dependsOn ?value }",
            ),
            "harbor-owner": (
                "Harbor",
                "si:owner",
                "GRAPH src:Assets { ?s cti:owner ?value }",
            ),
        }
        questions = {
            q["id"]: q["question"]
            for q in self.pack["questions"]
            if q["kind"] == "clarify"
        }
        self.assertEqual(set(questions), {"combined-" + k for k in readings})
        for key, (name, predicate, other) in readings.items():
            with self.subTest(question=key):
                self.assertIn(name, questions["combined-" + key])
                answers = []
                subjects = set()
                for pattern in (f"?s {predicate} ?value", other):
                    result, _ = self.runner.query(
                        f'SELECT ?s ?value WHERE {{ GRAPH bridge:names {{ ?s rdfs:label "{name}" }} '
                        f"{pattern} }}"
                    )
                    self.assertTrue(result.rows)
                    subjects.update(row[0] for row in result.rows)
                    answers.append({row[1] for row in result.rows})
                self.assertEqual(len(subjects), 2)
                self.assertTrue(answers[0].isdisjoint(answers[1]))

    def test_rescore(self):
        # Replay a saved correct answer without ever starting an Ask child.
        rescore = runpy.run_path(str(HERE.parents[1] / "scripts/eval-ask-rescore"))[
            "rescore"
        ]
        q = next(
            q for q in self.pack["questions"] if q["id"] == "combined-campaign-adr"
        )
        case = "c" * 64
        saved = {
            "id": q["id"],
            "answer": {"outcome": "answered", "result": {"query": q["gold"]}},
        }
        (self.root / (case + ".json")).write_text(json.dumps(saved))
        report = {
            "set": str(PACK),
            "setSha256": evaluation.digest(PACK),
            "binarySha256": evaluation.digest(self.sparkles),
            "dataSha256": evaluation.data_digest(self.runner.data),
            "pairs": ["offline/unused"],
            "cases": [
                {
                    "case": case,
                    "pair": "offline/unused",
                    "id": q["id"],
                    "correct": True,
                    "prf": [1, 1, 1],
                }
            ],
            "rows": [],
        }
        path = self.root / "report.json"
        path.write_text(json.dumps(report))
        result = rescore(
            path,
            self.sparkles,
            self.root / "scored",
            model_config=self.args.model_config,
        )
        self.assertTrue(result["cases"][0]["correct"])
        report["dataSha256"] = evaluation.data_digest(self.runner.data[::-1])
        path.write_text(json.dumps(report))
        with self.assertRaisesRegex(evaluation.Invalid, "data files differ"):
            rescore(path, self.sparkles, self.root / "wrong-order")


if __name__ == "__main__":
    unittest.main()

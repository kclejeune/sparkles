"""scripts/eval-graphrag without a provider: its run file, its data, its statistics and,
given SPARKLES_BINARY, a whole dry run against the fake API."""

import copy
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(ROOT / "testsuite/ask/eval_support"))
import eval_support as es  # noqa: E402
from evaluator import Invalid  # noqa: E402

loader = importlib.machinery.SourceFileLoader(
    "graphrag_under_test", str(ROOT / "scripts/eval-graphrag")
)
spec = importlib.util.spec_from_loader(loader.name, loader)
harness = importlib.util.module_from_spec(spec)
loader.exec_module(harness)

RUN = {
    "schema": 1,
    "binary": "/abs/sparkles",
    "binarySha256": "0" * 64,
    "ledger": "/abs/ledger/ledger.jsonl",
    "out": "/abs/out",
    "localCapNanodollars": 30_000_000_000,
    "carryover": {"name": "fresh", "nanodollars": 0},
    "effort": "medium",
    "maxOutputTokens": 8192,
    "requestTimeoutSecs": 180,
    "contextTokens": 200000,
    "answerModel": "claude-sonnet-5-5",
    "judgeModel": "claude-opus-5-5",
    "generatorModel": "claude-opus-5-5",
    "askDeadlineSecs": 300,
    "projectionMargin": 1.5,
    "priorNanodollars": {
        "localAsk": 1,
        "globalAsk": 1,
        "modelCall": 1,
        "buildRequest": 1,
    },
    "questions": "testsuite/graphrag/questions.json",
    "localQuestions": 20,
    "phases": ["acceptance", "evaluate"],
}


def split_run():
    run = copy.deepcopy(RUN)
    account = {k: run.pop(k) for k in harness.WALLET}
    run.update(
        providers={
            name: dict(account, ledger=f"/abs/{name}/ledger.jsonl")
            for name in ("anthropic", "openai", "gemini")
        },
        buildModel="gemini-4-hydrogen",
        answerModel="gpt-6-luna",
        judgeModel="claude-opus-5-6",
        generatorModel="claude-sonnet-5-6",
        dataset={
            "files": [
                "testsuite/memory/agent-memory/ontology/v1/ops-memory.ttl",
                "testsuite/memory/agent-memory/data/entities.ttl",
                "testsuite/memory/agent-memory/data/claims-dataset.trig",
                "testsuite/ask/packs/agent-context.trig",
                "testsuite/ask/packs/software-sbom.ttl",
                "testsuite/ask/packs/bio-kg.ttl",
                "testsuite/ask/packs/cyber-cti.trig",
                "testsuite/ask/packs/ecommerce-stress.ttl",
                "testsuite/ask/packs/multi-domain-bridges.trig",
            ],
            "localQuestionsFile": "testsuite/ask/packs/multi-domain-combined.json",
        },
    )
    return run


class RunFile(unittest.TestCase):
    def load(self, run):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d) / "run.json"
            path.write_text(json.dumps(run))
            return harness.load_run(path)

    def test_a_complete_run_file_loads(self):
        self.assertEqual(self.load(RUN)["judgeModel"], "claude-opus-5-5")

    def test_split_roles_and_controls(self):
        self.assertEqual(self.load(RUN)["buildModel"], RUN["answerModel"])
        run = self.load(split_run())
        local, chunks = harness.evaluation_data(run)
        self.assertEqual(len(local), 20)
        self.assertTrue(all(q["kind"] == "answerable" for q in local))
        self.assertEqual(chunks, [])
        run["dataset"] = {"files": "testsuite/ask/packs/bio-kg.ttl"}
        self.assertEqual(harness.evaluation_data(run), ([], []))

    def test_combined_pack_uses_every_declared_graph(self):
        dataset = split_run()["dataset"]
        pack = ROOT / dataset["localQuestionsFile"]
        declared = [(pack.parent / path).resolve() for path in json.loads(pack.read_text())["data"]]
        self.assertCountEqual([ROOT / path for path in dataset["files"]], declared)
        guide = (HERE / "README.md").read_text().split("## Other datasets", 1)[1]
        example = json.loads(guide.split("```json", 1)[1].split("```", 1)[0])
        self.assertEqual(example["dataset"], dataset)

    def test_chat_models_require_an_effort_before_preflight(self):
        for answer, judge in (("gpt-6-luna", "gpt-6.1-terra"), ("gemini-4-neon", "gemini-4-hydrogen")):
            run = dict(RUN, answerModel=answer, judgeModel=judge, generatorModel=judge)
            self.load(run)
            with self.subTest(answer=answer), self.assertRaisesRegex(Invalid, "effort"):
                self.load(dict(run, effort=None))
        self.assertIsNone(self.load(dict(RUN, effort=None))["effort"])

    def test_wallets_match_the_model_families(self):
        for name in ("gemini", "openai"):
            run = split_run()
            run["providers"][name]["localCapNanodollars"] = 50 * 10**9
            self.load(run)
            run["providers"][name]["carryover"] = {"name": "pilot", "nanodollars": 1}
            with self.assertRaises(Invalid):
                self.load(run)
        run = split_run()
        run["providers"]["openai"]["ledger"] = "/abs/gemini/other.jsonl"
        with self.assertRaises(Invalid):
            self.load(run)
        with self.assertRaises(Invalid):
            self.load(dict(RUN, answerModel="gpt-6-luna"))
        with self.assertRaises(Invalid):
            self.load(dict(RUN, dataset={"files": []}))

    def test_missing_estimate_cannot_admit_a_build(self):
        h = harness.Harness.__new__(harness.Harness)
        h.graphrag = lambda *args, **kwargs: (None, {})
        with self.assertRaisesRegex(Invalid, "estimate"):
            h.build("db")

    def test_admission_adds_roles_only_within_one_provider(self):
        h = harness.Harness.__new__(harness.Harness)
        h.run = dict(split_run(), projectionMargin=1)
        h.proxies = {
            k: SimpleNamespace(ledger=SimpleNamespace(cap=10, spent=lambda: 2))
            for k in h.run["providers"]
        }
        with tempfile.TemporaryDirectory() as directory:
            h.out = pathlib.Path(directory)
            costs = {"buildModel": 8, "answerModel": 5, "judgeModel": 4}
            h.admit_evaluation(costs)
            h.run["buildModel"] = h.run["answerModel"]
            with self.assertRaisesRegex(harness.Stop, "openai"):
                h.admit_evaluation(costs)

    def test_only_role_models_and_loopback_tokens_reach_children(self):
        run = self.load(split_run())
        proxies = {}
        for name, api in harness.px.APIS.items():
            models = [run[k] for k in harness.MODEL_FIELDS if run[k] in api.models]
            proxy = harness.px.Proxy(
                SimpleNamespace(provider=name), None, "raw-test-key", models, api=api
            )
            proxy.server_port = 1234
            proxies[name] = proxy
        with tempfile.TemporaryDirectory() as directory:
            h = harness.Harness(run, proxies, pathlib.Path(directory))
            config = json.loads(h.config.read_text())["models"]
            self.assertNotIn("raw-test-key", str((config, h.env, h.model_args)))
            self.assertEqual(set(config["providers"]), {"gemini", "openai"})
            self.assertNotIn(proxies["anthropic"].token, h.env.values())
            for role, providers in config["roles"].items():
                name = "gemini" if role == "community" else "openai"
                self.assertEqual(providers[0]["provider"], name)
                self.assertEqual(config["providers"][name]["allowedModels"], [providers[0]["model"]])
                self.assertIn(proxies[name].token, h.env.values())

    def test_refusals(self):
        for change in (
            {"judgeModel": "claude-sonnet-5-5"},
            {"answerModel": "gpt-4"},
            {"localCapNanodollars": 105_000_000_001},
            {"carryover": None},
            {"phases": []},
            {"phases": ["judge"]},
            {"priorNanodollars": {"localAsk": 1}},
            {"projectionMargin": 0.5},
            {"contextTokens": 0},
            {"binary": "relative/sparkles"},
            {"questions": None},
            {"extra": 1},
        ):
            with self.subTest(change=change), self.assertRaises(Invalid):
                self.load(dict(copy.deepcopy(RUN), **change))

    def test_generation_needs_no_questions_file(self):
        run = dict(copy.deepcopy(RUN), phases=["generate"], questions=None)
        self.assertEqual(self.load(run)["phases"], ["generate"])


class Data(unittest.TestCase):
    def test_two_clusters(self):
        lines = es.two_clusters(size=10).splitlines()
        # ten labels and 45 edges per cluster, and the bridge
        self.assertEqual(len(lines), 2 * (10 + 45) + 1)
        self.assertEqual(len(es.two_clusters(size=4, extra=3).splitlines()), 2 * 10 + 1 + 3)

    def test_demo_turtle_folds_in_the_sample(self):
        sample = {
            "prefixes": {"res": "http://example.org/resource/", "ex": "http://example.org/ontology#"},
            "documents": [
                {
                    "entities": [{"key": "_:new", "label": 'New "one"', "types": ["ex:Project"]}],
                    "facts": [{"s": "res:A", "p": "ex:contributesTo", "o": "_:new"}],
                }
            ],
        }
        text = es.demo_turtle("@prefix ex: <http://example.org/ontology#> .\n", sample)
        self.assertIn('res:ingested-new rdfs:label "New \\"one\\"" .', text)
        self.assertIn("res:ingested-new a ex:Project .", text)
        self.assertIn("res:A ex:contributesTo res:ingested-new .", text)

    def test_chunks_and_bm25(self):
        sample = {
            "documents": [
                {"id": "a", "title": "Storage", "text": "The storage team ships.\n\nNo blockers."},
                {"id": "b", "title": "Cache", "text": "The result cache project grows."},
            ]
        }
        chunks = es.chunks(sample)
        self.assertEqual([c["id"] for c in chunks], ["a#0", "a#1", "b#0"])
        self.assertEqual(es.bm25(chunks, "result cache", k=1)[0]["id"], "b#0")
        # Ties keep the source order.
        self.assertEqual([c["id"] for c in es.bm25(chunks, "zzz", k=3)], ["a#0", "a#1", "b#0"])


class Statistics(unittest.TestCase):
    def test_unclassified_is_a_miss_for_recall(self):
        cases = [
            {"label": label, "got": got}
            for label, got in [
                ("local", "local"),
                ("global", "global"),
                ("local", "global"),
                ("local", "unclassified"),
            ]
        ]
        scores = harness.routing_scores(cases)
        self.assertEqual(scores["global"], {"precision": 0.5, "recall": 1})
        self.assertEqual(scores["local"], {"precision": 1, "recall": 1 / 3})
        self.assertIsNone(harness.routing_scores([])["global"]["precision"])

    def test_grounding_requires_distinct_verified_communities_and_complete_support(self):
        a, b = ({"community": k, "found": True} for k in ("a", "b"))
        check = {"verdicts": ["yes"], "allFound": [True], "facts": [a, a, b], "complete": True}
        scores = harness.grounding_scores(
            [
                check,
                dict(check, facts=[a, a, dict(b, found=False)], allFound=[False]),
                dict(check, facts=[], verdicts=[], allFound=[], complete=False, claims=2),
            ]
        )
        self.assertEqual(scores["crossCommunityCoverage"], 1 / 3)
        self.assertEqual(scores["claimSupportRate"], 1 / 4)
        self.assertIsNone(harness.grounding_scores([])["claimSupportRate"])

    def test_chat_and_messages_cache_usage(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / "replies.jsonl"
            usage = {
                "gpt-6-luna": {"prompt_tokens": 100, "prompt_tokens_details": {"cached_tokens": 20}},
                "gemini-4-neon": {"prompt_tokens": 100},
                "claude-sonnet-5-6": {
                    "input_tokens": 50,
                    "cache_creation_input_tokens": 30,
                    "cache_read_input_tokens": 20,
                },
            }
            path.write_text(
                "".join(
                    json.dumps({"request": {"model": model}, "reply": {"usage": u}}) + "\n"
                    for model, u in usage.items()
                )
            )
            scores = harness.cache_stats(path)
            self.assertEqual(scores["claude-sonnet-5-6"], scores["gpt-6-luna"])
            self.assertEqual(scores["gpt-6-luna"]["readShare"], 0.2)
            self.assertEqual(scores["gemini-4-neon"]["hits"], 0)

    def test_markers_are_stripped(self):
        self.assertEqual(
            es.strip_markers("Work is on storage [2] and caching [ 1 ] [ 3 ]."),
            "Work is on storage and caching.",
        )

    def test_both_orders_count_from_the_first_answer(self):
        # Question 1: X wins as A and as B. Question 2: X wins as A, loses as B.
        scores = es.judge_scores(
            [
                ("q1", True, "A"),
                ("q1", False, "B"),
                ("q2", True, "A"),
                ("q2", False, "A"),
                ("q3", True, "tie"),
                ("q3", False, "tie"),
            ]
        )
        self.assertEqual(scores, {"q1": 1.0, "q2": 0.5, "q3": 0.5})

    def test_bootstrap_is_deterministic_and_brackets_the_mean(self):
        values = [0.0, 0.5, 1.0, 1.0, 0.5, 0.0, 1.0]
        a, b = es.bootstrap(values), es.bootstrap(values)
        self.assertEqual(a, b)
        self.assertLessEqual(a["low"], a["mean"])
        self.assertLessEqual(a["mean"], a["high"])
        self.assertIsNone(es.bootstrap([]))

    def test_stable_sample(self):
        items = [{"id": str(i)} for i in range(10)]
        self.assertEqual(
            es.stable_sample(items, lambda x: x["id"], 3),
            es.stable_sample(list(reversed(items)), lambda x: x["id"], 3),
        )

    def test_fake_uses_the_entity_and_reports_in_the_prompt(self):
        report = {
            "type": "object",
            "properties": {
                "rating": {"type": "integer"},
                "findings": {"type": "array", "items": {"type": "object"}},
            },
        }
        reply = es.fake_answer(report, "E1 <a>\nE2 <b>\nFacts:\n[1] <b> <p> <c>")
        self.assertEqual(reply["findings"][0]["entities"], [2])
        mapping = {
            "type": "object",
            "properties": {
                "points": {"type": "array", "items": {"type": "object"}},
            },
        }
        reply = es.fake_answer(mapping, [{"text": "F3.1 Text.\nF4.1 Text."}])
        self.assertEqual(reply["points"][0]["findings"], ["F3.1", "F4.1"])

    def test_fill_follows_the_schema(self):
        self.assertEqual(es.fill(harness.judge_schema())["comprehensiveness"]["winner"], "A")
        value = es.fill(
            {
                "type": "object",
                "properties": {
                    "scope": {"type": "string", "enum": ["local", "global"]},
                    "cites": {"type": "array", "items": {"type": "integer"}},
                    "rating": {"type": "integer", "minimum": 0},
                },
            }
        )
        self.assertEqual(value, {"scope": "global", "cites": [1], "rating": 5})


class Answers(unittest.TestCase):
    def test_a_marker_after_the_full_stop_belongs_to_the_sentence_before(self):
        self.assertEqual(
            harness.claims("Storage builds. [ 1 ] Research builds [ 2 ] [ 3 ]. No marker here."),
            [
                {"sentence": "Storage builds.", "points": [1]},
                {"sentence": "Research builds.", "points": [2, 3]},
                {"sentence": "No marker here.", "points": []},
            ],
        )

    def test_coverage_requires_ask_markers_and_summary_citations(self):
        h = SimpleNamespace(
            run=RUN,
            evidence={
                ("db", iri): [{"fact": iri, "found": True, "community": iri}] for iri in ("a", "b")
            },
            call=lambda *args, **kwargs: {"claims": [{"n": 1, "supported": "yes"}]},
        )
        out = {
            "points": [{"n": 1, "findings": ["a"]}, {"n": 2, "findings": ["b"]}],
            "reports": [{"findings": [{"iri": iri, "cites": ["fact"]} for iri in ("a", "b")]}],
        }
        for text, citations, count, unlinked, covered in (
            ("Two groups. [ 1 ] [ 2 ]", [1, 2], 2, 0, 1),
            ("Two groups [1, 2].", [1, 2], 0, 0, 0),
            ("Two groups [ 1 ] [ 2 ].", [1], 2, 1, 0),
        ):
            with self.subTest(text=text):
                out["summary"] = {"text": text, "citations": citations}
                links = harness.cited_points(out)
                self.assertEqual((links["markers"], links["unlinked"]), (count, unlinked))
                checked = harness.citation_check(h, "db", "question", out)
                scores = harness.grounding_scores([checked])
                self.assertEqual(scores["crossCommunityCoverage"], covered)
                self.assertEqual(scores["claimSupportRate"], covered)

    def test_an_ask_that_chose_no_scope_is_unclassified(self):
        def mode(**kw):
            return harness.mode_of(dict({"returncode": 0, "outcome": "answered"}, **kw))

        self.assertEqual(mode(mode="global"), "global")
        self.assertEqual(mode(mode="local"), "local")
        # A query that failed its repairs still came from a draft that chose local.
        self.assertEqual(mode(mode="local", outcome="failed"), "local")
        self.assertEqual(
            mode(mode="local", outcome="clarify", clarify={"id": "mention"}), "unclassified"
        )
        self.assertEqual(mode(mode="local", outcome="clarify", clarify={"id": "draft"}), "local")
        self.assertEqual(mode(outcome="error", returncode=2), "unclassified")
        self.assertEqual(mode(mode="local", returncode=2), "unclassified")

    def test_only_a_local_answer_or_draft_clarification_answers_locally(self):
        def local(**kw):
            return harness.answered_locally(dict({"returncode": 0, "mode": "local"}, **kw))

        self.assertTrue(local(outcome="answered"))
        self.assertTrue(local(outcome="clarify", clarify={"id": "draft"}))
        self.assertFalse(local(outcome="clarify", clarify={"id": "mention"}))
        self.assertFalse(local(outcome="failed"))
        self.assertFalse(local(outcome="answered", mode="global"))

    def test_every_marker_must_reach_cited_findings(self):
        out = {
            "mode": "global",
            "summary": {"text": "Work is on storage [1] and caching [2].", "citations": [1, 2]},
            "points": [
                {"n": 1, "findings": ["r#f1"]},
                {"n": 2, "findings": ["r#f2"]},
            ],
            "reports": [
                {
                    "findings": [
                        {"iri": "r#f1", "cites": ["<<( <a> <b> <c> )>>"]},
                        {"iri": "r#f2", "cites": []},
                    ]
                }
            ],
        }
        self.assertEqual(harness.cited_points(out)["unlinked"], 1)
        out["reports"][0]["findings"][1]["cites"] = ["r#f9"]
        self.assertEqual(harness.cited_points(out)["unlinked"], 0)
        out["summary"]["text"] = "No markers."
        self.assertEqual(harness.cited_points(out)["markers"], 0)


class ByteBound(unittest.TestCase):
    def test_only_community_requests_are_measured(self):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d) / "replies.jsonl"
            report = {"type": "object", "properties": {"rating": {"type": "integer"}}}
            other = {"type": "object", "properties": {"points": {"type": "array"}}}
            lines = [
                {
                    "request": {
                        "model": "m",
                        "messages": [{"role": "user", "content": "x" * 1000}],
                        "output_config": {"format": {"type": "json_schema", "schema": s}},
                    },
                    "reply": {"usage": {"input_tokens": n}},
                }
                for s, n in ((report, 300), (other, 999))
            ]
            path.write_text("".join(json.dumps(x) + "\n" for x in lines))
            m = harness.byte_bound_measure(path)
            self.assertEqual(m["requests"], 1)
            self.assertEqual(m["maxInputTokens"], 300)
            self.assertLess(m["maxInputOverBound"], 1)
            self.assertIsNone(harness.byte_bound_measure(pathlib.Path(d) / "absent"))


@unittest.skipUnless(os.environ.get("SPARKLES_BINARY"), "set SPARKLES_BINARY to a release binary")
class DryRun(unittest.TestCase):
    def run_fake(self, config):
        binary = os.environ["SPARKLES_BINARY"]
        with tempfile.TemporaryDirectory() as d:
            questions = pathlib.Path(d) / "q.json"
            questions.write_text(
                json.dumps(
                    {
                        "questions": [
                            {
                                "id": "g1",
                                "kind": "global",
                                "question": "What are the main areas of work?",
                            }
                        ]
                    }
                )
            )
            run = dict(
                copy.deepcopy(config),
                binary=binary,
                binarySha256=harness.digest(binary),
                questions=str(questions),
                localQuestions=2,
                priorNanodollars={k: 1_000_000 for k in harness.PRIORS},
            )
            path = pathlib.Path(d) / "run.json"
            path.write_text(json.dumps(run))
            p = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(ROOT / "scripts/eval-graphrag"),
                    "--run",
                    str(path),
                    "--dry-run",
                ],
                capture_output=True,
                check=False,
                text=True,
                timeout=900,
                cwd=d,
            )
            self.assertEqual(p.returncode, 0, p.stderr)
            summary = json.loads(pathlib.Path(p.stdout.split("summary in ")[1].strip()).read_text())
            return summary

    def test_three_providers_and_mixed_graphs(self):
        summary = self.run_fake(dict(split_run(), phases=["generate", "evaluate"]))
        self.assertEqual(set(summary["ledgers"]), {"openai", "gemini", "anthropic"})
        for ledger in summary["ledgers"].values():
            self.assertGreater(ledger["requests"], 1)
            self.assertEqual(ledger["unresolvedNanodollars"], 0)
        ev = summary["phases"]["evaluate"]
        self.assertEqual(len(ev["winRates"]), 3)
        self.assertEqual(ev["localQuestions"], 2)
        self.assertNotIn("text", ev["latencySeconds"])
        self.assertEqual(ev["citations"]["global-fine"]["crossCommunityCoverage"], 1)
        self.assertEqual(ev["citations"]["global-fine"]["claimSupportRate"], 1)
        self.assertTrue(all(b["detail"]["failed"] == 0 for b in ev["builds"].values()))
        self.assertGreater(summary["byteBound"]["requests"], 0)

    def test_every_phase_runs_against_the_fake(self):
        summary = self.run_fake(dict(RUN, phases=["acceptance", "generate", "evaluate"]))
        examples = summary["phases"]["acceptance"]["examples"]
        for name in ("A1", "A3", "A4", "A6", "A7", "A8"):
            self.assertTrue(examples[name]["pass"], (name, examples[name]))
        ev = summary["phases"]["evaluate"]
        self.assertEqual(ev["questions"], 1)
        self.assertEqual(ev["levelsUsed"]["global-coarse"], [0])
        self.assertEqual(ev["classification"]["unclassified"], 0)
        self.assertTrue(ev["citations"]["global-fine"]["citedFacts"] > 0)
        self.assertEqual(len(ev["winRates"]), 6)
        self.assertEqual(summary["ledger"]["unresolvedNanodollars"], 0)


if __name__ == "__main__":
    unittest.main()

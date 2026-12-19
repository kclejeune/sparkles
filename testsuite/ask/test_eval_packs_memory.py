"""Offline checks of the two agent packs through the actual Ask evaluator."""

import collections
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PACKS = ("agent-memory", "agent-context")
ASK_ANSWERS = {"memory-stale": False, "context-closed": True}
loader = importlib.machinery.SourceFileLoader(
    "eval_memory_packs", str(ROOT / "scripts/eval-ask")
)
spec = importlib.util.spec_from_loader(loader.name, loader)
evaluation = importlib.util.module_from_spec(spec)
loader.exec_module(evaluation)


def complexity(query):
    """Count C18 §5.5 features for the flat SELECT and ASK patterns in these packs."""
    # As in ask/complexity.rs, FILTER NOT EXISTS counts as a negation.
    # Its expression contributes no joins or vocabulary terms.
    body, negations = re.subn(r"FILTER NOT EXISTS \{[^{}]*\}", "", query)
    negations += body.count("!BOUND(")
    body, elements = re.subn(r"VALUES \?\w+ \{[^{}]*\}", "", body)
    if re.search(r"\b(UNION|BIND|MINUS|HAVING|SERVICE)\b|\{\s*SELECT", body):
        raise ValueError("extend the pack complexity check for this query shape")
    # Each GRAPH or OPTIONAL adds one element to its parent and has its own
    # (elements - 1) joins, so the total is the number of leaf elements minus one.
    terms = set()
    triples = re.findall(
        r"(?:[{}.]\s*(?:\?\w+|[\w-]+:[\w-]+)\s+|;\s+)"
        r"(a|\?\w+|[\w:/-]+[+*]?)\s+(\S+)",
        body,
    )
    for predicate, obj in triples:
        for step in predicate.split("/"):
            elements += 1
            if step.startswith("?") or step.endswith(("*", "+")):
                continue
            terms.add(step)
            if step == "a" and not obj.startswith("?"):
                terms.add(obj)
    aggregates = query.count("COUNT(") + query.count("GROUP BY")
    return elements - 1 + 2 * (aggregates + negations) + max(0, len(terms) - 6)


def binary():
    override = os.environ.get("SPARKLES_BIN") or os.environ.get("SPARKLES_BINARY")
    if override:
        path = Path(override).expanduser().resolve()
        if not path.is_file() or not os.access(path, os.X_OK):
            raise ValueError(f"Sparkles binary is missing or not executable: {path}")
        return path
    paths = (ROOT / "target" / profile / "sparkles" for profile in ("debug", "release"))
    binaries = [p for p in paths if p.is_file() and os.access(p, os.X_OK)]
    if binaries:
        return max(binaries, key=lambda p: p.stat().st_mtime_ns)
    command = ["mbx", "build", "--bin", "sparkles"]
    if shutil.which("systemd-run"):
        command = [
            "systemd-run",
            "--user",
            "--scope",
            "-p",
            "MemoryMax=12G",
            "-p",
            "MemorySwapMax=2G",
            "-p",
            "OOMPolicy=continue",
            *command,
        ]
    subprocess.run(command, cwd=ROOT, check=True)
    return ROOT / "target/debug/sparkles"


class AgentPacks(unittest.TestCase):
    def test_questions(self):
        ids = set()
        for name in PACKS:
            args = evaluation.parse_args(
                ["--set", str(HERE / "packs" / f"{name}.json"), "--sparkles", "unused"]
            )
            questions = evaluation.load_questions(args)["questions"]
            counts = collections.Counter(q["kind"] for q in questions)
            self.assertEqual(set(counts), {"answerable", "clarify", "unanswerable"})
            self.assertIn(len(questions), range(30, 36))
            self.assertIn(counts["clarify"], range(2, 5))
            self.assertIn(counts["unanswerable"], range(3, 6))
            for q in questions:
                with self.subTest(question=q["id"]):
                    self.assertNotIn(q["id"], ids)
                    ids.add(q["id"])
                    self.assertTrue(q["category"] and q["question"].strip())
                    if q["kind"] == "answerable":
                        self.assertEqual(q["complexity"], complexity(q["gold"]))
                    else:
                        self.assertNotIn("gold", q)
                        self.assertNotIn("complexity", q)

    def test_gold(self):
        sparkles = binary()
        sha = evaluation.digest(sparkles)
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / "models.json"
            config.write_text(
                json.dumps(
                    {"models": {"providers": {"offline": {"models": {"unused": {}}}}}}
                )
            )
            for name in PACKS:
                args = evaluation.parse_args(
                    [
                        "--sparkles",
                        str(sparkles),
                        "--sparkles-sha256",
                        sha,
                        "--set",
                        str(HERE / "packs" / f"{name}.json"),
                        "--model-config",
                        str(config),
                        "--pair",
                        "offline/unused",
                        "--out",
                        str(Path(tmp) / name),
                    ]
                )
                qset, out = evaluation.validate_args(args)
                runner = evaluation.Runner(args, qset, out)
                # Only the query child runs. Its --data inputs form a temporary
                # in-memory store, exactly as they do when scoring a live run.
                for q in qset["questions"]:
                    if q["kind"] != "answerable":
                        continue
                    with self.subTest(question=q["id"]):
                        answer = runner.gold(q)
                        self.assertEqual(runner.last_record["returncode"], 0)
                        if q["gold"].startswith("ASK "):
                            self.assertIs(type(answer), bool)
                            self.assertEqual(answer, ASK_ANSWERS[q["id"]])
                        else:
                            self.assertTrue(q["gold"].startswith("SELECT "))
                            self.assertTrue(answer.variables)
                            self.assertTrue(answer.rows)
                if name == "agent-memory":
                    self.check_visibility(runner)
                self.check_answers(name, runner.gold_cache, qset["prefixes"])

    def check_visibility(self, runner):
        # Both refusal probes must be empty for a public agent. Only the
        # security reviewer can distinguish the hidden claim from a missing one.
        hidden = runner.qset["prefixes"]["ex"] + "claim-security-billing-escalation"
        for scope, expected in (("public", set()), ("restricted", {hidden})):
            result, _ = runner.query(
                "SELECT ?claim WHERE { VALUES ?claim { "
                "ex:claim-security-billing-escalation ex:claim-security-billing-recovery "
                f"}} GRAPH g:proposals-{scope} {{ ?claim a ev:Claim }} }}"
            )
            self.assertEqual({row[0][1] for row in result.rows}, expected)

    def check_answers(self, name, answers, prefixes):
        # Non-empty results alone would miss stale ownership, scope leaks,
        # off-by-one interval boundaries and incomplete dependency traversals.
        def first_column(key):
            return {row[0][1] for row in answers[key].rows}

        if name == "agent-memory":

            def claims(*names):
                return {prefixes["ex"] + "claim-" + name for name in names}

            projected = claims(
                "billing-oncall-q1", "ledger-owner-v2", "ledger-runbook-audit"
            )
            self.assertEqual(first_column("memory-supports"), projected)
            self.assertEqual(
                first_column("memory-visible"),
                claims("billing-oncall-q1", "billing-batch-hypothesis"),
            )
            january = claims(
                "billing-oncall-q1", "ledger-owner-q1", "ledger-owner-mirror"
            )
            transfer = claims("ledger-owner-v2", "ledger-owner-not-platform")
            self.assertEqual(first_column("memory-handover"), january)
            self.assertEqual(
                first_column("memory-transfer"),
                (january | transfer) - claims("ledger-owner-q1"),
            )
            self.assertEqual(first_column("memory-overlap"), january | transfer)
        else:

            def resources(*names):
                return {prefixes["c"] + name for name in names}

            self.assertEqual(first_column("context-before"), resources("adr-23"))
            self.assertEqual(first_column("context-boundary"), resources("adr-31"))
            self.assertEqual(
                first_column("context-impact"),
                resources("plat-108", "jobs-110", "plat-114"),
            )
            self.assertEqual(
                first_column("context-unassigned"), resources("plat-114", "jobs-115")
            )


if __name__ == "__main__":
    unittest.main()

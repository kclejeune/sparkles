"""Check the domain packs offline with the same prefixes and scoring as eval-ask."""

import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest
from collections import Counter
from types import SimpleNamespace

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PACKS = HERE / "packs"
DOMAINS = ("software-sbom", "bio-kg", "cyber-cti", "ecommerce-stress")

loader = importlib.machinery.SourceFileLoader(
    "eval_ask_domains", str(ROOT / "scripts/eval-ask")
)
spec = importlib.util.spec_from_loader(loader.name, loader)
evaluation = importlib.util.module_from_spec(spec)
loader.exec_module(evaluation)


def sparkles_binary():
    def executable(path):
        return path.is_file() and os.access(path, os.X_OK)

    if override := os.environ.get("SPARKLES_BIN"):
        binary = pathlib.Path(override).resolve()
        if not executable(binary):
            raise ValueError(f"SPARKLES_BIN must name an executable file: {binary}")
        return binary

    debug = ROOT / "target/debug/sparkles"
    candidates = (debug, ROOT / "target/release/sparkles")
    available = [path for path in candidates if executable(path)]
    if available:
        return max(available, key=lambda path: path.stat().st_mtime_ns)

    command = ["mbx", "build", "--bin", "sparkles"]
    if systemd := shutil.which("systemd-run"):
        command = [
            systemd,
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
    if not executable(debug):
        raise FileNotFoundError(f"mbx did not produce an executable at {debug}")
    return debug


def complexity(algebra):
    """C18 §5.5 for these SELECTs, using qparse's expanded patterns and aggregates."""
    # Read the SSE tree so that a path sequence expanded to two triples counts
    # twice, and an aggregate reused in HAVING counts only once.
    stack = [[]]
    for token in re.findall(r'"(?:[^"\\]|\\.)*"|<[^<>\s]+>|[()]|[^()\s]+', algebra):
        if token == "(":
            stack.append([])
        elif token == ")":
            node = stack.pop()
            stack[-1].append(node)
        else:
            stack[-1].append(token)
    [[tree]] = stack
    terms = set()

    def score(node):
        op, *args = node
        if op == "bgp":
            for _, _, pred, obj, *_ in args:
                if pred.startswith("<"):
                    terms.add(pred)
                if (
                    pred == "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"
                    and obj.startswith("<")
                ):
                    terms.add(obj)
            return max(0, len(args) - 1)
        if op == "path":
            return 0
        if op in ("join", "leftjoin"):
            return 1 + score(args[0]) + score(args[1])
        if op == "group":
            keys, aggregates, inner = args
            return 2 * (bool(keys) + len(aggregates)) + score(inner)
        if op == "extend":
            # Ask skips projected aggregates directly over GROUP. A HAVING
            # filter between EXTEND and GROUP makes each alias a join.
            inner = args[-1]
            while inner[0] == "extend":
                inner = inner[-1]
            return (inner[0] != "group") + score(args[-1])
        if op == "filter":
            expr, inner = args
            # As in ask/complexity.rs, EXISTS bodies belong to the expression.
            negated = expr[0] == "!" and expr[1][0] in ("exists", "bound")
            return 2 * (negated + (inner[0] == "group")) + score(inner)
        if op in ("graph", "project", "distinct", "order", "slice"):
            return score(args[-1])
        raise ValueError(f"unsupported domain query operator {op}")

    return score(tree) + max(0, len(terms) - 6)


class DomainPacks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = sparkles_binary()

    def cli(self, *args):
        result = subprocess.run(
            [self.binary, *args],
            env=evaluation.leaf_environment(),
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def load_pack(self, name):
        return evaluation.load_questions(
            SimpleNamespace(set=PACKS / f"{name}.json", loc=None, only=None)
        )

    def bindings(self, db, query):
        output = self.cli(
            "query",
            "--loc",
            db,
            "--results",
            "json",
            "--outbound-block-private",
            "--outbound-allow",
            "no-remote-eval.invalid",
            query,
        )
        result = evaluation.strict_json(output)
        self.assertTrue(evaluation.answer_set(result).rows)
        # Preserve duplicate counts and the sequence of ranked results.
        rows = result["results"]["bindings"]
        if "ORDER BY" not in query:
            rows.sort(key=lambda row: json.dumps(row, sort_keys=True))
        return rows

    def test_schema(self):
        ids = set()
        for name in DOMAINS:
            with self.subTest(pack=name):
                pack = self.load_pack(name)
                self.assertTrue(pack["description"].strip())
                self.assertEqual(pack["dataset"], name)
                suffix = ".trig" if name == "cyber-cti" else ".ttl"
                self.assertEqual(pack["data"], name + suffix)
                data = (PACKS / pack["data"]).read_text()
                self.assertEqual(
                    pack["prefixes"],
                    dict(re.findall(r"@prefix (\w+): <([^>]+)>", data)),
                )
                questions = pack["questions"]
                low, high = (25, 30) if name == "ecommerce-stress" else (28, 32)
                self.assertTrue(low <= len(questions) <= high)
                counts = Counter(q["kind"] for q in questions)
                self.assertEqual(set(counts), {"answerable", "clarify", "unanswerable"})
                self.assertIn(counts["clarify"], (2, 3))
                self.assertIn(counts["unanswerable"], (3, 4))
                for q in questions:
                    self.assertNotIn(q["id"], ids)
                    ids.add(q["id"])
                    self.assertTrue(q["question"].strip() and q["category"].strip())
                    if q["kind"] == "answerable":
                        self.assertTrue(q["gold"].strip())
                        self.assertIs(type(q["complexity"]), int)
                    else:
                        self.assertNotIn("gold", q)
                        self.assertNotIn("complexity", q)

    def test_gold(self):
        for name in DOMAINS:
            pack = self.load_pack(name)
            header = evaluation.prefix_header(pack["prefixes"])
            with tempfile.TemporaryDirectory() as tmp:
                db = pathlib.Path(tmp) / name
                self.cli("load", "--create", "--loc", db, PACKS / pack["data"])
                for q in pack["questions"]:
                    if q["kind"] != "answerable":
                        continue
                    with self.subTest(pack=name, question=q["id"]):
                        query = header + q["gold"]
                        evaluation.offline_query(query)
                        algebra = self.cli("qparse", "--print", "algebra", query)
                        self.assertEqual(q["complexity"], complexity(algebra))
                        first = self.bindings(db, query)
                        self.assertEqual(first, self.bindings(db, query))

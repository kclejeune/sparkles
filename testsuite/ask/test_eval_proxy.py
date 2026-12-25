"""The proxy and ledger against loopback fakes. No test reaches a real provider."""

import http.client
import json
import pathlib
import socket
import sys
import tempfile
import threading
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "eval_support"))
import proxy as px
from evaluator import Invalid, leaf_environment

HAIKU, SONNET, OPUS, SONNET_56, OPUS_56 = px.MODELS
KEY = "sk-ant-FAKE-KEY-FOR-TESTS"
REPLY = {
    "id": "msg_x",
    "type": "message",
    "role": "assistant",
    "model": HAIKU,
    "content": [{"type": "text", "text": "{}"}],
    "stop_reason": "end_turn",
    "usage": {
        "input_tokens": 10,
        "output_tokens": 2,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "service_tier": "standard",
        "inference_geo": "global",
    },
}
BODY = json.dumps(REPLY).encode()
HAIKU_COST = 10 * 100 + 2 * 500
EPHEMERAL = {"type": "ephemeral"}
NO_WRITE = {"google": {"cache_control": {"mode": "off"}}}


def request(model=HAIKU, text="q", **extra):
    return dict(
        {
            "model": model,
            "max_tokens": 1024,
            "system": "s",
            "messages": [{"role": "user", "content": text}],
        },
        **extra,
    )


def raw(**kw):
    return json.dumps(request(**kw)).encode()


def wire_server(chunks, close=False):
    """One reply, byte for byte, on loopback. Returns the port."""
    srv = socket.socket()
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)

    def serve():
        conn, _ = srv.accept()
        with conn:
            data = b""
            while b"\r\n\r\n" not in data:
                more = conn.recv(65536)
                if not more:
                    break
                data += more
            head, _, rest = data.partition(b"\r\n\r\n")
            length = 0
            for line in head.split(b"\r\n"):
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            while len(rest) < length:  # An unread request would reset the connection.
                rest += conn.recv(65536)
            for chunk in chunks:
                conn.sendall(chunk)
        srv.close()

    threading.Thread(target=serve, daemon=True).start()
    return srv.getsockname()[1]


def framings(body):
    half = len(body) // 2
    head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
    return {
        "content-length": [
            head + b"Content-Length: %d\r\n\r\n" % len(body) + body,
        ],
        "chunked": [
            head
            + b"Transfer-Encoding: chunked\r\n\r\n"
            + b"%x\r\n" % half
            + body[:half]
            + b"\r\n"
            + b"%x\r\n" % (len(body) - half)
            + body[half:]
            + b"\r\n0\r\n\r\n"
        ],
        "close-delimited": [head + b"Connection: close\r\n\r\n" + body],
    }


class Upstream:
    """A scripted stand-in for HTTPUpstream. Each script entry is one reply."""

    def __init__(self, *script):
        self.script, self.calls = list(script), []

    def send(self, path, body, timeout):
        sent = json.loads(body)
        self.calls.append((path, sent))
        # By default the model asked for answers, as the API names it.
        step = (
            self.script.pop(0)
            if self.script
            else (200, [], json.dumps(dict(REPLY, model=sent.get("model"))).encode())
        )
        if isinstance(step, Exception):
            raise step
        return step


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="ask-proxy-")
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.ledgers = []

    def ledger(self, cap=10**10, carryover=None, name="ledger.jsonl"):
        ledger = px.Ledger(self.root / name, cap, carryover)
        self.ledgers.append(ledger)
        self.addCleanup(ledger.close)
        return ledger

    def proxy(self, upstream, **kw):
        ledger = kw.pop("ledger", None) or self.ledger()
        return px.Proxy(ledger, upstream, KEY, **kw)

    def lines(self, name="ledger.jsonl"):
        return [json.loads(x) for x in (self.root / name).read_text().splitlines()]


class Framing(Base):
    def test_cache_diagnostics_are_opt_in_and_scoped_by_model(self):
        self.assertNotIn("anthropic-beta", px.HTTPUpstream(KEY).headers())
        upstream = px.HTTPUpstream(KEY, cache_diagnostics=True)
        self.assertEqual(upstream.headers()["anthropic-beta"], "cache-diagnosis-2026-04-07")
        with self.assertRaises(Invalid):
            px.HTTPUpstream(KEY, api=px.OPENAI, cache_diagnostics=True)
        fake = Upstream()
        fake.cache_diagnostics = True
        proxy = self.proxy(fake)
        for model in (HAIKU, HAIKU, SONNET):
            body = dict(json.loads(raw()), model=model)
            self.assertEqual(proxy.handle(json.dumps(body).encode())[0], 200)
        self.assertEqual(
            [b["diagnostics"]["previous_message_id"] for _, b in fake.calls],
            [None, "msg_x", None],
        )
        self.assertEqual(proxy.ledger.report()["unresolvedNanodollars"], 0)

    def test_reply_framings_all_settle_at_the_exact_cost(self):
        for name, chunks in framings(BODY).items():
            with self.subTest(framing=name):
                port = wire_server(chunks)
                upstream = px.HTTPUpstream(KEY, "127.0.0.1", port, tls=False)
                ledger = self.ledger(name=name + ".jsonl")
                proxy = px.Proxy(ledger, upstream, KEY)
                status, _, body = proxy.handle(raw())
                self.assertEqual(status, 200)
                self.assertEqual(json.loads(body), REPLY)
                self.assertEqual(ledger.report()["settledNanodollars"], HAIKU_COST)
                self.assertEqual(ledger.report()["unresolvedNanodollars"], 0)

    def test_fixture_from_a_real_reply_when_present(self):
        path = HERE / "fixtures/anthropic-reply-headers.json"
        if not path.is_file():
            self.skipTest("the fixture is captured by the first paid preflight")
        fixture = json.loads(path.read_text())
        head = b"HTTP/1.1 %d OK\r\n" % fixture["message"]["status"]
        for key, value in fixture["message"]["headers"]:
            if key.lower() not in ("content-length", "transfer-encoding"):
                head += f"{key}: {value}\r\n".encode()
        chunked = head + b"Transfer-Encoding: chunked\r\n\r\n"
        chunked += b"%x\r\n" % len(BODY) + BODY + b"\r\n0\r\n\r\n"
        upstream = px.HTTPUpstream(KEY, "127.0.0.1", wire_server([chunked]), tls=False)
        proxy = px.Proxy(self.ledger(), upstream, KEY)
        self.assertEqual(proxy.handle(raw())[0], 200)

    def test_chunked_reply_is_not_refused(self):
        # The pilot's gate refused any Transfer-Encoding. http.client decodes it.
        port = wire_server(framings(BODY)["chunked"])
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        self.addCleanup(conn.close)
        conn.request("POST", "/v1/messages", body=b"{}")
        self.assertEqual(json.loads(conn.getresponse().read()), REPLY)

    def test_the_pilots_first_request_now_settles_at_its_exact_cost(self):
        # The pilot stopped with upstream_framing on its first request, a Haiku draft
        # of lookup-01, 7.3 s after it left. Its gate took only a single
        # Content-Length, so a 2xx reply in chunks was refused after the model had
        # run, and the reserve stayed at its bound. The same shape of reply, chunked
        # with the API's usual headers and a draft's usage, settles here exactly.
        usage = dict(REPLY["usage"], input_tokens=10240, output_tokens=380)
        body = json.dumps(dict(REPLY, usage=usage)).encode()
        head = (
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
            b"request-id: req_pilot\r\nanthropic-organization-id: org\r\n"
            b"Transfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n"
        )
        third = len(body) // 3
        parts = [body[:third], body[third : 2 * third], body[2 * third :]]
        wire = head + b"".join(b"%x\r\n" % len(p) + p + b"\r\n" for p in parts)
        wire += b"0\r\n\r\n"
        upstream = px.HTTPUpstream(KEY, "127.0.0.1", wire_server([wire]), tls=False)
        carry = {"name": "pilot", "cost": 1_002_560_000}
        ledger = self.ledger(cap=10**10, carryover=carry)
        proxy = px.Proxy(ledger, upstream, KEY)
        self.assertEqual(proxy.handle(raw())[0], 200)
        settle = self.lines()[-1]
        self.assertEqual(settle["cost"], 10240 * 100 + 380 * 500)
        self.assertEqual(settle["requestId"], "req_pilot")
        self.assertEqual(
            [h["target"] for h in ledger.report()["heldAtBound"]], ["carryover"]
        )

    def test_a_compressed_reply_is_decoded_and_settles_exactly(self):
        import gzip
        import zlib

        packed = {
            "gzip": gzip.compress(BODY),
            "deflate": zlib.compress(BODY),
        }
        for coding, data in packed.items():
            with self.subTest(coding=coding):
                wire = (
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                    + f"Content-Encoding: {coding}\r\n".encode()
                    + b"Content-Length: %d\r\n\r\n" % len(data)
                    + data
                )
                upstream = px.HTTPUpstream(
                    KEY, "127.0.0.1", wire_server([wire]), tls=False
                )
                ledger = self.ledger(name=coding + ".jsonl")
                status, _, body = px.Proxy(ledger, upstream, KEY).handle(raw())
                self.assertEqual((status, json.loads(body)), (200, REPLY))
                self.assertEqual(ledger.report()["settledNanodollars"], HAIKU_COST)

    def test_a_compression_bomb_is_a_lost_reply(self):
        import gzip

        data = gzip.compress(b" " * (px.RESPONSE_CAP + 10))
        wire = (
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n"
            + b"Content-Length: %d\r\n\r\n" % len(data)
            + data
        )
        upstream = px.HTTPUpstream(KEY, "127.0.0.1", wire_server([wire]), tls=False)
        ledger = self.ledger()
        self.assertEqual(px.Proxy(ledger, upstream, KEY).handle(raw())[0], 502)
        reserve, settle = self.lines()[-2:]
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(settle["status"], "failure:reply too large")


class Reconcile(Base):
    CARRY = {"name": "pilot", "cost": 1_002_560_000}

    def test_the_carryover_is_reconciled_to_the_billed_amount(self):
        ledger = self.ledger(cap=10**10, carryover=self.CARRY)
        self.assertEqual(ledger.spent(), self.CARRY["cost"])
        line = ledger.reconcile(
            "carryover", 1_600_000, "Console cost on 2026-10-15 for the pilot key"
        )
        self.assertEqual(line["previous"], self.CARRY["cost"])
        self.assertEqual(ledger.spent(), 1_600_000)
        self.assertEqual(ledger.report()["heldAtBound"], [])
        with self.assertRaises(Invalid):
            ledger.reconcile("carryover", 0, "again")
        ledger.close()
        again = px.Ledger(self.root / "ledger.jsonl", 10**10, self.CARRY)
        self.addCleanup(again.close)
        self.assertEqual(again.spent(), 1_600_000)
        self.assertEqual(again.report()["reconciled"][0]["target"], "carryover")

    def test_a_reconcile_needs_evidence_and_a_held_target(self):
        ledger = self.ledger(cap=10**10, carryover=self.CARRY)
        ok = ledger.reserve(HAIKU, 1000, "case")
        ledger.settle(ok, 30, "ok")
        for target, amount, evidence in (
            ("carryover", 5, ""),
            ("carryover", 5, "   "),
            ("carryover", 5, "x" * 1001),
            ("carryover", -1, "Console cost"),
            ("carryover", 1.5, "Console cost"),
            (ok, 5, "Console cost"),  # settled from its usage, so nothing is held
            (999, 5, "Console cost"),
            ("carryover", 5, "short"),
            ("carryover", 5, "Console\ncost of the day"),
            ("carryover", 5, " Console cost "),
            ("carryover", 10**12, "Console cost of the day"),
        ):
            with self.subTest(target=target, amount=amount):
                with self.assertRaises(Invalid):
                    ledger.reconcile(target, amount, evidence)
        self.assertEqual(ledger.spent(), self.CARRY["cost"] + 30)
        self.assertEqual(len(self.lines()), 4)  # no reconcile line was written

    def test_a_reply_without_usage_and_a_crashed_reserve_are_reconciled(self):
        reply = dict(REPLY)
        del reply["usage"]
        upstream = Upstream(
            (200, [("request-id", "req_1")], json.dumps(reply).encode())
        )
        ledger = self.ledger(cap=10**10, carryover=self.CARRY)
        px.Proxy(ledger, upstream, KEY).handle(raw())
        crashed = ledger.reserve(SONNET, 5000, "case-2")
        ledger.close()
        again = px.Ledger(self.root / "ledger.jsonl", 10**10, self.CARRY)
        self.addCleanup(again.close)
        held = {h["target"]: h for h in again.report()["heldAtBound"]}
        self.assertEqual(set(held), {"carryover", 1, crashed})
        self.assertEqual(held[1]["status"], "usage-unknown")
        self.assertEqual(held[1]["requestId"], "req_1")
        self.assertEqual(held[crashed]["status"], "unsettled")
        before = again.spent()
        again.reconcile(1, 2000, "usage export row req_1")
        again.reconcile(crashed, 0, "no request reached the API, per the Console log")
        self.assertEqual(
            again.spent(), before - held[1]["cost"] + 2000 - held[crashed]["cost"]
        )
        self.assertEqual(again.case_costs()[("case-2", SONNET)], 0)
        self.assertEqual(
            {h["target"] for h in again.report()["heldAtBound"]}, {"carryover"}
        )
        again.close()
        third = px.Ledger(self.root / "ledger.jsonl", 10**10, self.CARRY)
        self.addCleanup(third.close)
        self.assertEqual(third.spent(), before - held[1]["cost"] + 2000 - 5000)

    def test_a_tampered_reconcile_line_is_refused_on_replay(self):
        ledger = self.ledger(cap=10**10, carryover=self.CARRY)
        ledger.close()
        path = self.root / "ledger.jsonl"
        bad = {
            "op": "reconcile",
            "target": "carryover",
            "previous": 1,
            "cost": 0,
            "evidence": "Console cost of the day",
        }
        with path.open("a") as f:
            f.write(json.dumps(bad) + "\n")
        with self.assertRaises(Invalid):
            px.Ledger(path, 10**10, self.CARRY)

    def test_a_lower_bill_is_recorded_and_a_higher_one_needs_allow_raise(self):
        ledger = self.ledger(cap=10**10, carryover=self.CARRY)
        evidence = "Console cost of 2026-10-15"
        with self.assertRaises(Invalid):
            ledger.reconcile("carryover", self.CARRY["cost"] + 1, evidence)
        self.assertEqual(len(self.lines()), 2)
        line = ledger.reconcile("carryover", self.CARRY["cost"] + 1, evidence, True)
        self.assertIs(line["raise"], True)
        self.assertEqual(ledger.spent(), self.CARRY["cost"] + 1)
        ledger.close()
        again = px.Ledger(self.root / "ledger.jsonl", 10**10, self.CARRY)
        self.addCleanup(again.close)
        self.assertEqual(again.spent(), self.CARRY["cost"] + 1)
        lower = self.ledger(cap=10**10, carryover=self.CARRY, name="lower.jsonl")
        self.assertNotIn("raise", lower.reconcile("carryover", 1_600_000, evidence))
        self.assertEqual(lower.spent(), 1_600_000)

    def test_every_reconcile_check_runs_on_replay(self):
        good = {
            "op": "reconcile",
            "target": "carryover",
            "previous": self.CARRY["cost"],
            "cost": 1_600_000,
            "evidence": "Console cost of the day",
        }
        raised = self.CARRY["cost"] + 1
        cases = {
            "evidence": [dict(good, evidence="")],
            "type": [dict(good, cost="1600000")],
            "unknown target": [dict(good, target=7)],
            "twice": [good, dict(good, previous=1_600_000)],
            "raise without flag": [dict(good, cost=raised)],
            "flag not a bool": [dict(good, cost=raised, **{"raise": 1})],
            "past the hard cap": [dict(good, cost=px.HARD_CAP + 1, **{"raise": True})],
        }
        for name, lines in cases.items():
            with self.subTest(name):
                path = self.root / (name.replace(" ", "-") + ".jsonl")
                px.Ledger(path, 10**10, self.CARRY).close()
                with path.open("a") as f:
                    f.writelines(json.dumps(x) + "\n" for x in lines)
                with self.assertRaises(Invalid):
                    px.Ledger(path, 10**10, self.CARRY)


class Replay(Base):
    """A ledger is replayed strictly. Each case appends lines to a fresh ledger."""

    CARRY = {"name": "pilot", "cost": 500}

    def refused(self, *lines, carryover=CARRY):
        path = self.root / "tampered.jsonl"
        if path.exists():
            path.unlink()
        px.Ledger(path, 10**9, carryover).close()
        with path.open("a") as f:
            f.writelines(json.dumps(x) + "\n" for x in lines)
        with self.assertRaises(Invalid):
            px.Ledger(path, 10**9, carryover)

    def reserve(self, ident=1, bound=100):
        return {"op": "reserve", "id": ident, "model": HAIKU, "bound": bound}

    def settle(self, ident=1, cost=5):
        return {"op": "settle", "id": ident, "cost": cost, "status": "ok"}

    def test_a_valid_ledger_replays(self):
        path = self.root / "ok.jsonl"
        px.Ledger(path, 10**9, self.CARRY).close()
        with path.open("a") as f:
            for x in (self.reserve(), self.settle(), self.reserve(2)):
                f.write(json.dumps(x) + "\n")
        ledger = px.Ledger(path, 10**9, self.CARRY)
        self.addCleanup(ledger.close)
        self.assertEqual(ledger.spent(), 500 + 5 + 100)

    def test_negative_or_non_integer_amounts_are_refused(self):
        for lines in (
            [self.reserve(), self.settle(cost=-95)],
            [self.reserve(bound="100")],
            [self.reserve(bound=-1)],
            [self.reserve(bound=True)],
            [self.reserve(bound=1.5)],
            [self.reserve(), self.settle(cost=2.5)],
        ):
            with self.subTest(lines=lines):
                self.refused(*lines)

    def test_bad_ids_and_orphans_are_refused(self):
        for lines in (
            [self.reserve(ident=0)],
            [self.reserve(ident="1")],
            [self.reserve(), self.reserve()],
            [self.reserve(), self.settle(), self.reserve()],
            [self.settle(ident=9)],
            [self.reserve(), self.settle(), self.settle()],
            [dict(self.reserve(), model="claude-unknown")],
            [["not", "a", "line"]],
        ):
            with self.subTest(lines=lines):
                self.refused(*lines)

    def test_a_carryover_must_follow_the_header_once(self):
        self.refused({"carryover": "again", "cost": 1})
        self.refused({"carryover": "pilot", "cost": -500}, carryover=None)
        path = self.root / "late.jsonl"
        head = {"ledger": px.LEDGER_VERSION, "capNanodollars": 10**9}
        late = (head, self.reserve(), {"carryover": "pilot", "cost": 500})
        path.write_text("".join(json.dumps(x) + "\n" for x in late))
        with self.assertRaises(Invalid):
            px.Ledger(path, 10**9, self.CARRY)


class Rates(unittest.TestCase):
    def test_the_rate_table_is_pinned(self):
        # Anthropic's model and pricing documentation of October 2026, in nanodollars
        # per token: input, 5 minute write, 1 hour write, cache read, output.
        self.assertEqual(px.MODELS, (HAIKU, SONNET, OPUS, SONNET_56, OPUS_56))
        self.assertEqual(
            px.MODELS, ("claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5", "claude-sonnet-5-6", "claude-opus-5-6")
        )
        self.assertEqual(px.LONG_CONTEXT, 100000)
        self.assertEqual(
            px.RATES,
            {
                HAIKU: ((100, 125, 200, 10, 500), (500, 625, 1000, 50, 2500)),
                SONNET: ((2000, 2500, 4000, 100, 10000),) * 2,
                OPUS: ((4000, 5000, 8000, 200, 20000),) * 2,
                SONNET_56: ((2000, 2500, 4000, 100, 10000),) * 2,
                OPUS_56: ((4000, 5000, 8000, 200, 20000),) * 2,
            },
        )

    def test_cache_reads_on_every_model(self):
        usage = {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 1000}
        self.assertEqual(px.cost(HAIKU, usage), 1000 * 10)  # $0.01 per million
        self.assertEqual(px.cost(SONNET, usage), 1000 * 100)  # $0.10 per million
        self.assertEqual(px.cost(OPUS, usage), 1000 * 200)  # $0.20 per million
        big = dict(usage, cache_read_input_tokens=100001)
        self.assertEqual(px.cost(HAIKU, big), 100001 * 50)
        self.assertEqual(px.cost(OPUS, big), 100001 * 200)


class Errors(Base):
    def test_one_upstream_error_does_not_end_the_campaign(self):
        upstream = Upstream(px.UpstreamFailure("timeout", True))
        proxy = self.proxy(upstream)
        self.assertEqual(proxy.handle(raw())[0], 502)
        self.assertEqual(proxy.handle(raw())[0], 200)
        self.assertEqual(len(upstream.calls), 2)

    def test_529_then_200_both_reach_upstream_and_settle(self):
        error = (529, [("retry-after", "1")], b'{"type":"error"}')
        upstream = Upstream(error)
        proxy = self.proxy(upstream)
        status, headers, body = proxy.handle(raw())
        self.assertEqual((status, dict(headers)["retry-after"]), (529, "1"))
        self.assertEqual(body, b'{"type":"error"}')
        self.assertEqual(proxy.handle(raw())[0], 200)
        settles = [x for x in self.lines() if x.get("op") == "settle"]
        self.assertEqual([x["cost"] for x in settles], [0, HAIKU_COST])
        self.assertEqual(len(upstream.calls), 2)

    def test_timeout_after_send_settles_at_the_bound_and_dispatch_goes_on(self):
        upstream = Upstream(px.UpstreamFailure("timeout", True))
        proxy = self.proxy(upstream)
        proxy.handle(raw())
        reserve, settle = self.lines()[1:3]
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(proxy.handle(raw())[0], 200)

    def test_a_sent_request_whose_reply_was_lost_is_recorded(self):
        path = self.root / "replies.jsonl"
        proxy = self.proxy(Upstream(px.UpstreamFailure("timeout", True), px.UpstreamFailure("gaierror", False)),
                           replies=path)
        self.assertEqual(proxy.handle(raw())[0], 502)
        self.assertEqual(proxy.handle(raw())[0], 502)
        rows = [json.loads(x) for x in path.read_text().splitlines()]
        # the sent prompt counts for recall, and the one that never left is not there
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["status"], 502)
        self.assertIn("messages", rows[0]["request"])
        self.assertNotIn(KEY, path.read_text())

    def test_a_reply_naming_a_model_that_is_not_a_string_is_charged_as_unknown(self):
        for served in ([], {}, 7):
            with self.subTest(served=served):
                name = f"m{type(served).__name__}.jsonl"
                reply = dict(REPLY, model=served)
                path = self.root / f"r-{name}"
                proxy = self.proxy(Upstream((200, [], json.dumps(reply).encode())),
                                   ledger=self.ledger(name=name), replies=path)
                self.assertEqual(proxy.handle(raw())[0], 502)
                reserve, settle = [x for x in self.lines(name) if x.get("op") in ("reserve", "settle")]
                # charged as a reply of a model the table does not know
                self.assertEqual(settle["status"], "served-model-mismatch")
                self.assertGreater(settle["cost"], reserve["bound"])
                self.assertEqual(len(path.read_text().splitlines()), 1)

    def test_a_reply_that_breaks_the_pricing_is_held_at_its_bound(self):
        path = self.root / "r.jsonl"
        proxy = self.proxy(Upstream(), replies=path)

        def broken(*a):
            raise TypeError("unpriceable")

        with mock.patch.object(proxy.api, "cost", broken):
            self.assertEqual(proxy.handle(raw())[0], 502)
        reserve, settle = [x for x in self.lines() if x.get("op") in ("reserve", "settle")]
        self.assertEqual((settle["cost"], settle["status"]), (reserve["bound"], "failure:internal-TypeError"))
        self.assertEqual(len(path.read_text().splitlines()), 1)

    def test_failure_before_the_body_left_costs_nothing(self):
        proxy = self.proxy(Upstream(px.UpstreamFailure("gaierror", False)))
        proxy.handle(raw())
        self.assertEqual(self.lines()[2]["cost"], 0)

    def test_timeout_is_enforced_for_a_silent_server(self):
        srv = socket.socket()
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        self.addCleanup(srv.close)
        upstream = px.HTTPUpstream(KEY, "127.0.0.1", srv.getsockname()[1], tls=False)
        with self.assertRaises(px.UpstreamFailure) as caught:
            upstream.send("/v1/messages", b"{}", 0.3)
        self.assertTrue(caught.exception.sent)

    def test_missing_usage_settles_at_the_bound(self):
        replies = ({"model": HAIKU}, {"model": HAIKU, "usage": {"input_tokens": "x"}}, None)
        for n, reply in enumerate(replies):
            with self.subTest(reply=reply):
                data = b"not json" if reply is None else json.dumps(reply).encode()
                name = f"missing-{n}.jsonl"
                proxy = self.proxy(
                    Upstream((200, [], data)), ledger=self.ledger(name=name)
                )
                proxy.handle(raw())
                reserve, settle = self.lines(name)[-2:]
                self.assertEqual(settle["cost"], reserve["bound"])

    def test_additive_usage_fields_are_ignored(self):
        usage = dict(REPLY["usage"], speed="standard", surprise={"a": 1})
        self.assertEqual(px.cost(HAIKU, usage), HAIKU_COST)

    def test_priced_or_unknown_tiers_are_never_undercounted(self):
        usage = dict(REPLY["usage"])
        base = px.cost(SONNET, usage)
        # A US-only reply carries a premium on every model.
        for model in (HAIKU, SONNET, OPUS):
            exact = px.cost(model, usage)
            self.assertGreater(px.cost(model, dict(usage, inference_geo="us")), exact)
        self.assertGreaterEqual(
            px.cost(SONNET, dict(usage, inference_geo="us")), base * 11 // 10
        )
        # Anything unrecognised settles at the bound or at a large multiple.
        limit = 10**8
        for field, value in (
            ("service_tier", "priority"),
            ("inference_geo", "mars"),
            ("speed", "fast"),
        ):
            for model in (HAIKU, SONNET, OPUS):
                with self.subTest(field=field, model=model):
                    odd = dict(usage, **{field: value})
                    self.assertGreaterEqual(px.cost(model, odd, limit), limit)
                    self.assertGreaterEqual(
                        px.cost(model, odd), 6 * px.cost(model, usage)
                    )

    def test_a_settlement_above_its_bound_is_recorded(self):
        ledger = self.ledger()
        ident = ledger.reserve(HAIKU, 100)
        ledger.settle(ident, 101, "ok")
        self.assertEqual(ledger.report()["settledAboveBound"], 1)
        self.assertTrue(self.lines()[-1]["overBound"])

    def test_unrecognised_tier_settles_at_the_bound_in_the_ledger(self):
        reply = dict(REPLY, usage=dict(REPLY["usage"], speed="fast"))
        proxy = self.proxy(Upstream((200, [], json.dumps(reply).encode())))
        proxy.handle(raw())
        reserve, settle = self.lines()[-2:]
        self.assertGreaterEqual(settle["cost"], reserve["bound"])

    def test_cache_and_long_context_rates(self):
        usage = {
            "input_tokens": 100,
            "output_tokens": 10,
            "cache_creation_input_tokens": 30,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 10,
                "ephemeral_1h_input_tokens": 20,
            },
            "cache_read_input_tokens": 50,
        }
        self.assertEqual(
            px.cost(SONNET, usage),
            100 * 2000 + 10 * 2500 + 20 * 4000 + 50 * 100 + 10 * 10000,
        )
        usage = dict(usage, cache_creation={"ephemeral_5m_input_tokens": 1})
        self.assertIsNone(px.cost(SONNET, usage))
        big = {"input_tokens": 100001, "output_tokens": 1}
        self.assertEqual(px.cost(HAIKU, big), 100001 * 500 + 2500)

    def test_any_other_upstream_fault_settles_at_the_bound(self):
        proxy = self.proxy(Upstream(RuntimeError("boom " + KEY)))
        status, _, body = proxy.handle(raw())
        self.assertEqual(status, 502)
        self.assertNotIn(KEY.encode(), body)
        reserve, settle = self.lines()[-2:]
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(settle["status"], "failure:internal-RuntimeError")
        self.assertEqual(proxy.ledger.report()["unresolvedNanodollars"], 0)

    def test_a_header_error_never_carries_the_key(self):
        bad = KEY + "\n"
        port = wire_server(framings(BODY)["content-length"])
        upstream = px.HTTPUpstream(bad, "127.0.0.1", port, tls=False)
        with self.assertRaises(px.UpstreamFailure) as caught:
            upstream.send("/v1/messages", b"{}", 5)
        self.assertNotIn(KEY, str(caught.exception))
        self.assertIsNone(caught.exception.__cause__)
        self.assertEqual(caught.exception.reason, "ValueError")

    def test_the_key_is_stripped_and_checked_once(self):
        self.assertEqual(px.clean_key(KEY + "\n"), KEY)
        for bad in ("", "  ", "sk-ant a", "sk-ant\x00a", "sk-ant-é"):
            with self.subTest(bad=bad), self.assertRaises(Invalid) as caught:
                px.clean_key(bad)
            self.assertNotIn("sk-ant", str(caught.exception))

    def test_x_gzip_decodes_and_a_corrupt_gzip_settles_at_the_bound(self):
        import gzip

        for coding, data, exact in (
            ("x-gzip", gzip.compress(BODY), True),
            ("gzip", gzip.compress(BODY)[:-12] + b"garbage-tail", False),
        ):
            with self.subTest(coding=coding, exact=exact):
                wire = (
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                    + f"Content-Encoding: {coding}\r\n".encode()
                    + b"Content-Length: %d\r\n\r\n" % len(data)
                    + data
                )
                upstream = px.HTTPUpstream(
                    KEY, "127.0.0.1", wire_server([wire]), tls=False
                )
                name = f"{coding}-{exact}.jsonl"
                ledger = self.ledger(name=name)
                px.Proxy(ledger, upstream, KEY).handle(raw())
                reserve, settle = self.lines(name)[-2:]
                if exact:
                    self.assertEqual(settle["cost"], HAIKU_COST)
                else:
                    self.assertEqual(settle["cost"], reserve["bound"])
                    self.assertEqual(settle["status"], "usage-unknown")


class Cap(Base):
    def test_boundary(self):
        limit = px.bound(
            HAIKU, len(json.dumps(self.sent(), separators=(",", ":"))), 1024
        )
        exact = self.proxy(
            Upstream(), ledger=self.ledger(cap=limit, name="exact.jsonl")
        )
        self.assertEqual(exact.handle(raw())[0], 200)
        short = self.proxy(
            Upstream(), ledger=self.ledger(cap=limit - 1, name="short.jsonl")
        )
        self.assertEqual(short.handle(raw())[0], 402)
        self.assertEqual(short.cap_refusals, 1)
        self.assertEqual(short.upstream.calls, [])
        self.assertEqual(len(self.lines("short.jsonl")), 1)

    def sent(self):
        """The body as the proxy forwards it, which sets stream and effort."""
        upstream = Upstream()
        self.proxy(upstream, ledger=self.ledger(name="probe.jsonl")).handle(raw())
        return upstream.calls[0][1]

    def test_size_based_bound(self):
        # The worst Opus request at the 128 KiB cap stays near a dollar.
        worst = px.bound(OPUS, px.REQUEST_CAP, 4096)
        self.assertLess(worst, 1.3 * 10**9)
        self.assertGreater(worst, 1.0 * 10**9)

    def test_cached_requests_are_bounded_at_the_write_rate(self):
        # Sparkles marks the system text and the dataset's grounding for the cache.
        cached = {
            "system": [{"type": "text", "text": "s", "cache_control": EPHEMERAL}],
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "dataset", "cache_control": EPHEMERAL},
                        {"type": "text", "text": "question"},
                    ],
                }
            ],
        }
        for model in px.MODELS:
            with self.subTest(model=model):
                plain = px.bound(model, 1000, 64)
                five = px.bound(model, 1000, 64, "5m")
                hour = px.bound(model, 1000, 64, "1h")
                self.assertLess(plain, five)
                self.assertLess(five, hour)
                # a reply that wrote every input token of the bound at the hour rate
                # costs no more than the bound
                tokens = 2 * 1000 + 8192
                usage = {
                    "input_tokens": 0,
                    "output_tokens": 64,
                    "cache_creation_input_tokens": tokens,
                    "cache_creation": {"ephemeral_1h_input_tokens": tokens},
                }
                self.assertLessEqual(px.cost(model, usage), hour)
                usage = dict(
                    usage, cache_creation={"ephemeral_5m_input_tokens": tokens}
                )
                self.assertLessEqual(px.cost(model, usage), five)
        upstream = Upstream()
        proxy = self.proxy(upstream)
        status, _, _ = proxy.handle(raw(**cached))
        self.assertEqual(status, 200)
        sent = upstream.calls[0][1]
        self.assertEqual(sent["system"], cached["system"])
        self.assertEqual(sent["messages"], cached["messages"])
        reserve = next(line for line in self.lines() if "bound" in line)
        payload = json.dumps(sent, separators=(",", ":"), ensure_ascii=False).encode()
        self.assertEqual(reserve["bound"], px.bound(HAIKU, len(payload), 1024, "5m"))
        hour = dict(
            cached,
            system=[
                {
                    "type": "text",
                    "text": "s",
                    "cache_control": EPHEMERAL | {"ttl": "1h"},
                }
            ],
        )
        hour["messages"] = [{"role": "user", "content": "q"}]
        self.assertEqual(px.cache_ttl(hour), "1h")
        self.assertIsNone(px.cache_ttl(request()))

    def test_replay_counts_unsettled_reserves_and_carryover(self):
        carry = {"name": "pilot", "cost": 500}
        ledger = self.ledger(cap=10**9, carryover=carry)
        ident = ledger.reserve(HAIKU, 1000, "case")
        ledger.settle(ledger.reserve(HAIKU, 700, "case"), 30, "ok")
        ledger.close()
        again = px.Ledger(self.root / "ledger.jsonl", 10**9, carry)
        self.addCleanup(again.close)
        self.assertEqual(again.spent(), 500 + 30 + 1000)
        self.assertEqual(again.next_id, ident + 2)
        again.close()
        for cap, carryover in (
            (10**9 + 1, carry),
            (10**9, None),
            (10**9, {"name": "x", "cost": 1}),
        ):
            with self.subTest(cap=cap, carryover=carryover), self.assertRaises(Invalid):
                px.Ledger(self.root / "ledger.jsonl", cap, carryover)

    def test_lock_and_unknown_version(self):
        ledger = self.ledger()
        with self.assertRaises(Invalid):
            px.Ledger(self.root / "ledger.jsonl", ledger.cap)
        ledger.close()
        path = self.root / "ledger.jsonl"
        for text in (
            '{"ledger":3,"capNanodollars":1}\n',
            '{"ledger":1,"capNanodollars":1}\n',
            '{"ledger":2,"capNanodollars":1}\n{"op":"settle","id":9}\n',
            '{"ledger":2,"capNanodollars":2}\n',
        ):
            with self.subTest(text=text):
                path.write_text(text)
                with self.assertRaises(Invalid):
                    px.Ledger(path, 1)
        self.assertFalse((self.root / "ledger.jsonl.lock").exists())

    def test_stale_lock_of_a_dead_owner_is_recovered_and_a_live_one_is_not(self):
        import subprocess

        dead = subprocess.Popen([sys.executable, "-c", "pass"])
        dead.wait()
        lock = self.root / "ledger.jsonl.lock"
        lock.write_text(str(dead.pid))
        ledger = self.ledger()  # The owner is gone, so the lock is stale.
        self.assertEqual(lock.read_text(), str(__import__("os").getpid()))
        ledger.close()
        self.assertFalse(lock.exists())
        for owner in (str(__import__("os").getpid()), "", "not a pid"):
            with self.subTest(owner=owner):
                lock.write_text(owner)
                with self.assertRaises(Invalid):
                    px.Ledger(self.root / "ledger.jsonl", 10**10)
                self.assertTrue(lock.exists())
                lock.unlink()

    def test_the_cap_is_global_not_per_ledger_file(self):
        carry = {"name": "pilot", "cost": 1_002_560_000}
        self.assertEqual(px.HARD_CAP, 105 * 10**9)
        with self.assertRaises(Invalid):
            px.Ledger(self.root / "big.jsonl", px.HARD_CAP, carry)  # with carryover
        with self.assertRaises(Invalid):
            px.Ledger(self.root / "none.jsonl", px.HARD_CAP + 1)
        self.ledger(cap=px.HARD_CAP - carry["cost"], carryover=carry)
        # A second ledger file beside the first is refused for a real run.
        with self.assertRaises(Invalid):
            px.require_single_ledger(self.root / "other.jsonl")
        px.require_single_ledger(self.root / "ledger.jsonl")

    def test_wait_idle_waits_for_a_request_in_flight(self):
        gate, started = threading.Event(), threading.Event()

        class Slow(Upstream):
            def send(self, path, body, timeout):
                started.set()
                gate.wait(5)
                return super().send(path, body, timeout)

        proxy = self.proxy(Slow())
        proxy.set_case("c")
        thread = threading.Thread(target=proxy.handle, args=(raw(),))
        thread.start()
        started.wait(5)
        self.assertFalse(proxy.wait_idle(0.05))  # Still in flight.
        gate.set()
        self.assertTrue(proxy.wait_idle(5))
        thread.join(5)
        self.assertEqual(proxy.case_cost("c"), HAIKU_COST)

    def test_concurrent_reserves_never_pass_the_cap(self):
        ledger = self.ledger(cap=1000)
        barrier = threading.Barrier(16)
        admitted, refused = [], []

        def take():
            barrier.wait(5)
            for _ in range(10):
                try:
                    admitted.append(ledger.reserve(HAIKU, 7, "race"))
                except px.CapExceeded:
                    refused.append(1)

        threads = [threading.Thread(target=take) for _ in range(16)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(10)
        self.assertEqual(len(admitted), 1000 // 7)
        self.assertEqual(len(set(admitted)), len(admitted))
        self.assertLessEqual(ledger.spent(), 1000)
        self.assertEqual(len(refused), 160 - 1000 // 7)

    def test_costs_by_case_and_model(self):
        proxy = self.proxy(Upstream())
        proxy.set_case("c1")
        proxy.handle(raw())
        proxy.handle(raw())
        proxy.set_case(None)
        proxy.handle(raw())
        self.assertEqual(proxy.ledger.case_costs(), {("c1", HAIKU): 2 * HAIKU_COST})


class ConcurrentCases(Base):
    def test_a_case_hold_keeps_other_cases_from_its_share(self):
        ledger = self.ledger(cap=1000)
        self.assertTrue(ledger.hold("a", 600))
        self.assertFalse(ledger.hold("b", 500))  # 600 held and 500 more pass 1000
        self.assertTrue(ledger.hold("b", 400))
        # b may not spend into what a still holds, though the cap has room.
        with self.assertRaises(px.CapExceeded):
            ledger.reserve(HAIKU, 401, "b")
        ident = ledger.reserve(HAIKU, 400, "b")
        ledger.settle(ident, 400, "ok")
        # a spends within its own hold.
        ident = ledger.reserve(HAIKU, 600, "a")
        ledger.settle(ident, 100, "ok")
        ledger.release("a")
        ledger.release("b")
        self.assertTrue(ledger.hold("c", 500))
        self.assertLessEqual(ledger.spent(), 1000)
        with self.assertRaises(Invalid):
            ledger.hold("c", 1)

    def test_a_hold_covers_only_what_its_case_spends_after_it(self):
        ledger = self.ledger(cap=1600)
        ident = ledger.reserve(HAIKU, 600, "a")  # an earlier run of the same case
        ledger.settle(ident, 600, "ok")
        self.assertTrue(ledger.hold("a", 600))
        self.assertTrue(ledger.hold("b", 400))
        with self.assertRaises(px.CapExceeded):
            ledger.reserve(HAIKU, 401, "b")
        ident = ledger.reserve(HAIKU, 600, "a")
        ledger.settle(ident, 600, "ok")
        self.assertLessEqual(ledger.spent(), 1600)

    def test_case_tokens_route_requests_and_replies_flush_in_order(self):
        proxy = self.proxy(Upstream(), replies=self.root / "replies.jsonl")
        proxy.ordered_replies = True
        ta, tb = proxy.open_case("a"), proxy.open_case("b")
        self.assertEqual(proxy.case_for(ta), "a")
        self.assertEqual(proxy.case_for(proxy.token), None)
        self.assertIs(proxy.case_for("unknown"), False)
        proxy.handle(raw(text="b1"), "b")
        proxy.handle(raw(text="a1"), "a")
        proxy.handle(raw(text="a2"), "a")
        self.assertFalse((self.root / "replies.jsonl").exists())
        proxy.flush_replies("a")
        proxy.flush_replies("b")
        texts = [
            json.loads(x)["request"]["messages"][0]["content"]
            for x in (self.root / "replies.jsonl").read_text().splitlines()
        ]
        self.assertEqual(texts, ["a1", "a2", "b1"])
        self.assertEqual(proxy.case_cost("a"), 2 * HAIKU_COST)
        self.assertTrue(proxy.wait_idle(1, case="a"))
        proxy.close_case(ta)
        self.assertIs(proxy.case_for(ta), False)

    def test_a_refusal_counts_for_its_own_case(self):
        proxy = self.proxy(Upstream(), ledger=self.ledger(cap=1))
        status, _, _ = proxy.handle(raw(), "a")
        self.assertEqual(status, 402)
        self.assertEqual((proxy.refusals_for("a"), proxy.refusals_for("b")), (1, 0))


class Preflight(Base):
    def test_every_model_is_tried_with_the_runs_request_shape(self):
        upstream = Upstream()
        proxy = self.proxy(upstream, models=px.MODELS)
        result = px.preflight(proxy, upstream)
        sent = [body for path, body in upstream.calls if path == "/v1/messages"]
        self.assertEqual([b["model"] for b in sent], list(px.MODELS))
        for body in sent:
            self.assertEqual(body["output_config"]["format"]["type"], "json_schema")
            self.assertEqual(body["output_config"]["effort"], "medium")
            self.assertIs(body["stream"], False)
        self.assertEqual(set(result["models"]), set(px.MODELS))

    def test_a_failing_model_stops_the_preflight(self):
        ok = (200, [], BODY)
        for bad in ((400, [], b'{"type":"error"}'), (401, [], b"{}")):
            with self.subTest(status=bad[0]):
                upstream = Upstream(ok, ok, bad)  # count_tokens, haiku, sonnet
                proxy = self.proxy(
                    upstream,
                    ledger=self.ledger(name=f"pre-{bad[0]}.jsonl"),
                    models=px.MODELS,
                )
                with self.assertRaises(Invalid):
                    px.preflight(proxy, upstream)

    def test_identifying_headers_are_not_recorded(self):
        headers = [
            ("content-type", "application/json"),
            ("anthropic-organization-id", "org-secret"),
            ("anthropic-workspace-id", "ws-secret"),
            ("anthropic-ratelimit-requests-limit", "50"),
            ("request-id", "req_1"),
            ("set-cookie", "c"),
        ]
        upstream = Upstream((200, headers, BODY), (200, headers, BODY))
        result = px.preflight(self.proxy(upstream), upstream)
        for recorded in (result["countTokens"], result["message"]):
            self.assertEqual(
                recorded["headers"], [["content-type", "application/json"]]
            )

    def test_a_reply_that_is_not_the_requested_json_stops_the_preflight(self):
        text = dict(REPLY, content=[{"type": "text", "text": "not json"}])
        upstream = Upstream((200, [], BODY), (200, [], json.dumps(text).encode()))
        proxy = self.proxy(upstream)
        with self.assertRaises(Invalid):
            px.preflight(proxy, upstream)


class Requests(Base):
    def test_refused_requests_cost_nothing(self):
        upstream = Upstream()
        proxy = self.proxy(upstream)
        for body in (
            raw(tools=[{"name": "t"}]),
            raw(tool_choice={"type": "tool"}),
            raw(model="claude-unknown"),
            raw(max_tokens=100000),
            raw(system="x" * 200000),
            b"[]",
            raw(messages=[{"role": "user", "content": "q", "cache_control": {}}]),
            raw(service_tier="priority"),
            raw(prompt_cache_key="sparkles-ask-test"),
            raw(extra_body=NO_WRITE),
            raw(messages=[{"role": "user", "content": [{"type": "image"}]}]),
            raw(system=[{"type": "text", "text": "s", "citations": []}]),
            raw(system=[{"type": "text", "text": "s", "cache_control": {"type": "x"}}]),
            raw(
                system=[
                    {
                        "type": "text",
                        "text": "s",
                        "cache_control": EPHEMERAL | {"ttl": "2h"},
                    }
                ]
            ),
            raw(system=[{"type": "text", "text": "s", "cache_control": EPHEMERAL}] * 5),
            raw(
                system=[
                    {
                        "type": "text",
                        "text": "s",
                        "cache_control": EPHEMERAL | {"ttl": "1h"},
                    },
                    {"type": "text", "text": "t", "cache_control": EPHEMERAL},
                ]
            ),
            raw(cache_control=EPHEMERAL),
            raw(output_config={"format": {"cache_control": EPHEMERAL}}),
            raw(messages=[{"role": "user", "content": []}]),
        ):
            with self.subTest(body=body[:60]):
                self.assertEqual(proxy.handle(body)[0], 400)
        self.assertEqual(upstream.calls, [])
        self.assertEqual(len(self.lines()), 1)

    def test_proxy_sets_stream_effort_and_keeps_the_schema(self):
        upstream = Upstream()
        proxy = self.proxy(upstream, effort="medium")
        schema = {"format": {"type": "json_schema", "schema": {"type": "object"}}}
        proxy.handle(raw(stream=True, output_config=schema))
        sent = upstream.calls[0][1]
        self.assertIs(sent["stream"], False)
        self.assertEqual(sent["output_config"]["effort"], "medium")
        self.assertEqual(sent["output_config"]["format"], schema["format"])
        self.assertEqual(upstream.calls[0][0], "/v1/messages")

    def test_key_never_appears_in_children_ledger_or_replies(self):
        echo = dict(REPLY, content=[{"type": "text", "text": "the key is " + KEY}])
        upstream = Upstream(
            (200, [], json.dumps(echo).encode()),
            (400, [], ("bad " + KEY).encode()),
        )
        proxy = self.proxy(upstream)
        status, _, body = proxy.handle(raw())
        self.assertEqual(status, 200)
        self.assertNotIn(KEY.encode(), body)
        self.assertIn(b"[REDACTED]", body)
        self.assertNotIn(KEY.encode(), proxy.handle(raw())[2])
        self.assertNotIn(KEY, (self.root / "ledger.jsonl").read_text())
        server = proxy.serve()
        self.addCleanup(server.server_close)
        config = json.dumps(proxy.config())
        self.assertNotIn(KEY, config)
        self.assertNotIn(
            KEY, json.dumps(leaf_environment({"SPARKLES_EVAL_GATE_TOKEN": proxy.token}))
        )
        self.assertIn(f"127.0.0.1:{server.server_port}", config)
        # The context is the server's default unless the run sets it.
        provider = proxy.config()["models"]["providers"]["evaluation"]
        self.assertNotIn("contextTokens", provider)
        provider = proxy.config(200000)["models"]["providers"]["evaluation"]
        self.assertEqual(provider["contextTokens"], 200000)

    def test_requests_and_replies_are_recorded_without_the_key(self):
        echo = dict(REPLY, content=[{"type": "text", "text": "key " + KEY}])
        upstream = Upstream(
            (200, [("request-id", "req_9")], json.dumps(echo).encode()),
            (529, [], b"overloaded " + KEY.encode()),
        )
        path = self.root / "replies.jsonl"
        proxy = self.proxy(upstream, replies=path)
        proxy.set_case("c1")
        proxy.handle(raw(text="question " + KEY))
        proxy.handle(raw())
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        text = path.read_text()
        self.assertNotIn(KEY, text)
        first, second = (json.loads(x) for x in text.splitlines())
        self.assertEqual(
            (first["case"], first["model"], first["status"]), ("c1", HAIKU, 200)
        )
        self.assertEqual((first["requestId"], second["requestId"]), ("req_9", None))
        # A fault while recording never costs the request its reply.
        broken = self.proxy(
            Upstream(),
            ledger=self.ledger(name="broken.jsonl"),
            replies=self.root / "no-dir" / "r.jsonl",
        )
        self.assertEqual(broken.handle(raw())[0], 200)
        self.assertEqual(
            first["request"]["messages"][0]["content"], "question [REDACTED]"
        )
        self.assertEqual(first["reply"]["content"][0]["text"], "key [REDACTED]")
        self.assertEqual(first["reply"]["usage"], REPLY["usage"])
        self.assertEqual(second["status"], 529)
        self.assertEqual(second["reply"], "overloaded [REDACTED]")

    def test_served_route_needs_the_token(self):
        proxy = self.proxy(Upstream())
        server = proxy.serve()
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        def post(token, path="/v1/messages"):
            conn = http.client.HTTPConnection(
                "127.0.0.1", server.server_port, timeout=5
            )
            conn.request(
                "POST",
                path,
                raw(),
                {"x-api-key": token, "content-length": str(len(raw()))},
            )
            return conn.getresponse().status

        self.assertEqual(post("wrong"), 401)
        self.assertEqual(post(proxy.token, "/other"), 401)
        self.assertEqual(post(proxy.token), 200)


LUNA, TERRA, SOL, SOL_62 = px.OPENAI_MODELS
CHAT_REPLY = {
    "id": "chatcmpl-x",
    "object": "chat.completion",
    "model": LUNA + "-2026-09-30",
    "choices": [{"index": 0, "message": {"role": "assistant", "content": '{"ok":true}'},
                 "finish_reason": "stop"}],
    "usage": {
        "prompt_tokens": 1000,
        "completion_tokens": 40,
        "prompt_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300},
        "completion_tokens_details": {"reasoning_tokens": 30},
    },
    "service_tier": "default",
}


def chat(model=LUNA, **extra):
    return json.dumps(
        dict(
            {
                "model": model,
                "messages": [{"role": "system", "content": "s"},
                             {"role": "user", "content": "q"}],
                "max_completion_tokens": 1024,
                "response_format": {"type": "json_object"},
            },
            **extra,
        )
    ).encode()


class OpenAI(Base):
    def ledger(self, cap=10**10, carryover=None, name="ledger.jsonl"):
        ledger = px.Ledger(self.root / name, cap, carryover, provider="openai")
        self.addCleanup(ledger.close)
        return ledger

    def proxy(self, upstream, **kw):
        ledger = kw.pop("ledger", None) or self.ledger()
        return px.Proxy(ledger, upstream, KEY, px.OPENAI_MODELS, api=px.OPENAI, **kw)

    def reply(self, **changes):
        return (200, [("x-request-id", "req_1")], json.dumps(dict(CHAT_REPLY, **changes)).encode())

    def test_the_rate_table_is_pinned(self):
        # OpenAI's pricing page of 2026-11-01, standard tier, in nanodollars per token:
        # input, 30 minute write, 12 hour write, cache read, output, up to 272K and above.
        self.assertEqual(px.OPENAI_MODELS, ("gpt-6-luna", "gpt-6.1-terra", "gpt-6.1-sol", "gpt-6.2-sol"))
        self.assertEqual(px.OPENAI_LONG_CONTEXT, 272000)
        self.assertEqual(
            px.OPENAI_RATES,
            {
                LUNA: ((100, 125, 250, 10, 500), (200, 250, 500, 20, 750)),
                TERRA: ((1000, 1250, 2500, 50, 5000), (2000, 2500, 5000, 100, 7500)),
                SOL: ((2000, 2500, 5000, 100, 10000), (4000, 5000, 10000, 200, 15000)),
                SOL_62: ((2000, 2500, 5000, 100, 10000), (4000, 5000, 10000, 200, 15000)),
            },
        )
        self.assertEqual(
            px.HARD_CAPS,
            {"anthropic": 105 * 10**9, "openai": 50 * 10**9, "gemini": 50 * 10**9},
        )

    def test_cost_splits_reads_writes_and_long_context(self):
        u = CHAT_REPLY["usage"]
        self.assertEqual(px.openai_cost(LUNA, u), 100 * 100 + 300 * 125 + 600 * 10 + 40 * 500)
        self.assertEqual(px.openai_cost(SOL, u), 100 * 2000 + 300 * 2500 + 600 * 100 + 40 * 10000)
        # unreported writes are all charged as writes
        bare = {"prompt_tokens": 1000, "completion_tokens": 0}
        self.assertEqual(px.openai_cost(TERRA, bare), 1000 * 1250)
        long = {"prompt_tokens": 272001, "completion_tokens": 1,
                "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0}}
        self.assertEqual(px.openai_cost(LUNA, long), 272001 * 200 + 750)
        self.assertIsNone(px.openai_cost(LUNA, dict(u, prompt_tokens=10)))
        self.assertIsNone(px.openai_cost(LUNA, dict(u, prompt_tokens_details=[])))
        self.assertIsNone(px.openai_cost("claude-haiku-5-5", u))
        # another tier is charged at least the bound and the largest premium
        exact = px.openai_cost(LUNA, u)
        self.assertEqual(px.openai_cost(LUNA, u, 10**9, "priority"), 10**9)
        self.assertEqual(px.openai_cost(LUNA, u, 0, "flex"), exact * px.UNKNOWN_PREMIUM)

    def test_a_request_is_checked_forwarded_and_settled(self):
        upstream = Upstream(self.reply())
        proxy = self.proxy(upstream, effort="medium")
        status, headers, body = proxy.handle(chat())
        self.assertEqual(status, 200)
        path, sent = upstream.calls[0]
        self.assertEqual(path, "/v1/chat/completions")
        self.assertEqual((sent["reasoning_effort"], sent["service_tier"], sent["stream"]),
                         ("medium", "default", False))
        settle = [x for x in self.lines() if x.get("op") == "settle"][0]
        self.assertEqual(settle["status"], "ok")
        self.assertEqual(settle["cost"], px.openai_cost(LUNA, CHAT_REPLY["usage"]))
        self.assertEqual(settle["requestId"], "req_1")
        head = self.lines()[0]
        self.assertEqual(head, {"ledger": 3, "provider": "openai", "capNanodollars": 10**10})

    def test_openai_forwards_the_prompt_cache_key(self):
        upstream = Upstream(self.reply())
        proxy = self.proxy(upstream)
        key = "a" * 64
        self.assertEqual(proxy.handle(chat(prompt_cache_key=key))[0], 200)
        self.assertEqual(upstream.calls[0][1]["prompt_cache_key"], key)

    def test_refusals_cost_nothing(self):
        upstream = Upstream()
        proxy = self.proxy(upstream)
        for raw in [
            chat(model="gpt-4o"),
            chat(max_completion_tokens=10**6),
            chat(max_tokens=10),
            chat(tools=[]),
            chat(service_tier="priority"),
            chat(prompt_cache_options={"mode": "explicit"}),
            chat(prompt_cache_key=None),
            chat(prompt_cache_key=123),
            chat(prompt_cache_key=""),
            chat(prompt_cache_key="a" * 65),
            chat(prompt_cache_key="café"),
            chat(prompt_cache_key="\ud800"),
            chat(extra_body=NO_WRITE),
            chat(messages=[{"role": "user", "content": [{"type": "image_url"}]}]),
            chat(messages=[{"role": "tool", "content": "x"}]),
            chat(response_format={"type": "text"}),
        ]:
            with self.subTest(raw=raw):
                self.assertEqual(proxy.handle(raw)[0], 400)
        self.assertEqual(upstream.calls, [])
        self.assertEqual(len(self.lines()), 1)

    def test_another_served_model_is_charged_its_bound_and_refused(self):
        proxy = self.proxy(Upstream(self.reply(model=TERRA)))
        self.assertEqual(proxy.handle(chat())[0], 502)
        settle = [x for x in self.lines() if x.get("op") == "settle"][0]
        reserve = [x for x in self.lines() if x.get("op") == "reserve"][0]
        self.assertEqual(settle["status"], "served-model-mismatch")
        self.assertEqual(settle["cost"], reserve["bound"])
        for served, ok in [(LUNA, True), (LUNA + "-2026-09-30", True),
                           (LUNA + "-mini", False), (LUNA + "-2026-09-30x", False)]:
            self.assertEqual(bool(px.OPENAI.served(LUNA, {"model": served})), ok, served)

    def test_a_reply_of_another_model_is_priced_at_its_rates(self):
        usage = {"prompt_tokens": 1000, "completion_tokens": 1024,
                 "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0}}
        proxy = self.proxy(Upstream(self.reply(model=SOL + "-2026-10-01", usage=usage)))
        self.assertEqual(proxy.handle(chat())[0], 502)
        settle = [x for x in self.lines() if x.get("op") == "settle"][-1]
        self.assertGreaterEqual(settle["cost"], px.openai_cost(SOL, usage))
        # a model the table does not know is charged past the dearest model's bound
        proxy = self.proxy(Upstream(self.reply(model="gpt-7", usage=usage)), ledger=self.ledger(name="b.jsonl"))
        self.assertEqual(proxy.handle(chat())[0], 502)
        settle = [x for x in self.lines("b.jsonl") if x.get("op") == "settle"][-1]
        dearest = px.openai_bound(SOL, len(json.dumps(json.loads(chat()), separators=(",", ":"))) + 50, 1024)
        self.assertGreater(settle["cost"], px.openai_cost(SOL, usage) * px.UNKNOWN_PREMIUM - 1)
        self.assertGreater(settle["cost"], dearest // 2)

    def test_mismatch_charges_keep_the_premium_and_the_tier(self):
        tiny = {"prompt_tokens": 1, "completion_tokens": 1}
        proxy = self.proxy(Upstream(self.reply(model="gpt-7", usage=tiny)))
        proxy.handle(chat())
        settle = [x for x in self.lines() if x.get("op") == "settle"][-1]
        payload = json.dumps(proxy.prepare(chat()), separators=(",", ":"), ensure_ascii=False)
        dearest = px.openai_bound(SOL, len(payload.encode()), 1024)
        self.assertGreaterEqual(settle["cost"], dearest * px.UNKNOWN_PREMIUM)
        usage = {"prompt_tokens": 1000, "completion_tokens": 1024,
                 "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0}}
        ledger = self.ledger(name="b.jsonl")
        proxy = self.proxy(Upstream(self.reply(model=SOL, usage=usage, service_tier="priority")), ledger=ledger)
        proxy.handle(chat())
        settle = [x for x in self.lines("b.jsonl") if x.get("op") == "settle"][-1]
        self.assertGreaterEqual(settle["cost"], px.openai_cost(SOL, usage) * px.UNKNOWN_PREMIUM)

    def test_a_mismatch_charge_is_held_and_reconcilable_after_reopening(self):
        ledger = self.ledger()
        proxy = self.proxy(Upstream(self.reply(model="gpt-7", usage={"prompt_tokens": 1, "completion_tokens": 1})),
                           ledger=ledger)
        proxy.handle(chat())
        settle = [x for x in self.lines() if x.get("op") == "settle"][-1]
        ledger.close()
        again = px.Ledger(self.root / "ledger.jsonl", 10**10, provider="openai")
        self.addCleanup(again.close)
        held = {h["target"]: h for h in again.report()["heldAtBound"]}
        self.assertEqual(held[settle["id"]]["status"], "served-model-mismatch")
        self.assertEqual(held[settle["id"]]["cost"], settle["cost"])
        before = again.spent()
        again.reconcile(settle["id"], 30, "usage export row req_1")
        self.assertEqual(again.spent(), before - settle["cost"] + 30)

    def test_inconsistent_cache_counts_keep_the_bound(self):
        for details in [{"cached_tokens": 2000}, {"cached_tokens": 600, "cache_write_tokens": 600}]:
            u = {"prompt_tokens": 1000, "completion_tokens": 0, "prompt_tokens_details": details}
            self.assertIsNone(px.openai_cost(LUNA, u), details)
        proxy = self.proxy(Upstream(self.reply(usage={"prompt_tokens": 1000, "completion_tokens": 0,
                                                      "prompt_tokens_details": {"cached_tokens": 2000}})))
        self.assertEqual(proxy.handle(chat())[0], 200)
        reserve, settle = [x for x in self.lines() if x.get("op") in ("reserve", "settle")]
        self.assertEqual((settle["status"], settle["cost"]), ("usage-unknown", reserve["bound"]))

    def test_the_bound_covers_a_write_of_every_input_token(self):
        u = {"prompt_tokens": 2 * 500 + 8192, "completion_tokens": 1024,
             "prompt_tokens_details": {"cache_write_tokens": 2 * 500 + 8192}}
        for model in px.OPENAI_MODELS:
            self.assertGreaterEqual(px.openai_bound(model, 500, 1024), px.openai_cost(model, u))

    def test_the_child_token_comes_from_the_bearer_header(self):
        self.assertEqual(px.OPENAI.child_token({"authorization": "Bearer abc"}), "abc")
        self.assertEqual(px.OPENAI.child_token({"x-api-key": "abc"}), "")
        self.assertEqual(px.OPENAI.headers("k")["authorization"], "Bearer k")

    def test_ledgers_keep_their_provider(self):
        self.ledger().close()
        with self.assertRaises(Invalid):
            px.Ledger(self.root / "ledger.jsonl", 10**10)  # read as an Anthropic ledger
        with self.assertRaises(Invalid):
            px.Ledger(self.root / "other.jsonl", 50 * 10**9 + 1, provider="openai")
        # a version 2 ledger is an Anthropic ledger
        old = self.root / "old.jsonl"
        old.write_text('{"ledger":2,"capNanodollars":5}\n')
        px.Ledger(old, 5).close()
        with self.assertRaises(Invalid):
            px.Ledger(old, 5, provider="openai")
        with self.assertRaises(Invalid):
            px.Proxy(px.Ledger(self.root / "a.jsonl", 5), Upstream(), KEY, api=px.OPENAI)

    def test_preflight_asks_each_model_for_the_schema(self):
        upstream = Upstream(*[self.reply(model=m) for m in px.OPENAI_MODELS])
        proxy = self.proxy(upstream, effort="medium")
        result = px.preflight(proxy, upstream)
        self.assertIsNone(result["countTokens"])
        self.assertEqual([b["model"] for _, b in upstream.calls], list(px.OPENAI_MODELS))
        self.assertTrue(all(b["response_format"]["json_schema"]["strict"] for _, b in upstream.calls))
        self.assertNotIn("x-request-id", json.dumps(result))

    def test_the_child_configuration_is_an_openai_reasoning_provider(self):
        proxy = self.proxy(Upstream(), effort="medium")
        proxy.server_port = 5
        p = proxy.config(200000)["models"]["providers"]["evaluation"]
        self.assertEqual((p["kind"], p["endpoint"], p["reasoningEffort"]),
                         ("openai", "http://127.0.0.1:5/v1", "medium"))
        # a repair repeats the first draft's message, so it reads the cached question
        self.assertEqual(p["promptCaching"], {"enabled": True})
        self.assertEqual(p["headers"], {"X-Sparkles-Upstream": "api.openai.com"})


class Gemini(Base):
    def ledger(self):
        ledger = px.Ledger(self.root / "ledger.jsonl", 40 * 10**9, provider="gemini")
        self.addCleanup(ledger.close)
        return ledger

    def test_prompt_cache_key_is_openai_only(self):
        upstream = Upstream()
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        proxy.server_port = 5
        provider = proxy.config()["models"]["providers"]["evaluation"]
        self.assertEqual(provider["headers"], {"X-Sparkles-Upstream": px.GEMINI.host})
        body = chat(model=px.GEMINI_MODELS[0], prompt_cache_key="sparkles-ask-test")
        self.assertEqual(proxy.handle(body)[0], 400)
        self.assertEqual(upstream.calls, [])

    def test_only_the_exact_google_cache_write_opt_out_is_forwarded(self):
        model = px.GEMINI_MODELS[2]
        reply = dict(CHAT_REPLY, model=model, usage={
            "prompt_tokens": 100, "completion_tokens": 40, "total_tokens": 140,
        })
        upstream = Upstream((200, [], json.dumps(reply).encode()))
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        for extra in [
            None, [], {}, "off", {"cache_control": {"mode": "off"}},
            {"google": {}},
            {"google": {"cache_control": {"mode": "on"}}},
            {"google": {"cache_control": {"mode": "off", "ttl": "1h"}}},
            {"google": {"cache_control": {"mode": "off"}, "tools": []}},
            dict(NO_WRITE, other={}),
        ]:
            with self.subTest(extra=extra):
                self.assertEqual(proxy.handle(chat(model=model, extra_body=extra))[0], 400)
        self.assertEqual(proxy.handle(chat(model=model, cache_control={"mode": "off"}))[0], 400)
        self.assertEqual(upstream.calls, [])
        self.assertEqual(len(self.lines()), 1)
        self.assertEqual(proxy.handle(chat(model=model, extra_body=NO_WRITE))[0], 200)
        self.assertEqual(upstream.calls[0][1]["extra_body"], NO_WRITE)
        self.assertEqual(px.GEMINI.preflight_request(model, proxy)["extra_body"], NO_WRITE)

    def test_cost_uses_cached_input_and_all_output_including_thinking(self):
        usage = {
            "prompt_tokens": 1000,
            "completion_tokens": 40,
            "total_tokens": 1140,
            "prompt_tokens_details": {"cached_tokens": 600},
            "completion_tokens_details": {"reasoning_tokens": 100},
        }
        hydrogen, neon, helium = px.GEMINI_MODELS
        self.assertEqual(px.gemini_cost(hydrogen, usage), 1_695_000)
        self.assertEqual(px.gemini_cost(neon, usage), 3_390_000)
        self.assertEqual(px.gemini_cost(helium, usage), 1_695_000)
        self.assertEqual(
            px.gemini_cost(neon, dict(usage, completion_tokens_details=None)), 3_390_000
        )
        self.assertIsNone(px.gemini_cost(neon, dict(usage, completion_tokens=140)))
        self.assertIsNone(px.gemini_cost(neon, dict(usage, completion_tokens=39)))
        self.assertIsNone(px.gemini_cost(neon, dict(usage, total_tokens=1039)))
        self.assertIsNone(px.gemini_cost(neon, dict(usage, prompt_tokens_details=[])))
        self.assertIsNone(px.gemini_cost(neon, dict(usage, prompt_tokens=599)))

    def test_route_translation_and_ledger_reserve(self):
        model = px.GEMINI_MODELS[0]
        usage = {"prompt_tokens": 100, "completion_tokens": 40, "total_tokens": 200}
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()), (503, [], b"{}"))
        proxy = px.Proxy(self.ledger(), upstream, KEY, effort="medium", api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model))[0], 200)
        self.assertEqual(proxy.handle(chat(model=model))[0], 503)
        self.assertEqual(proxy.handle(chat(model=model, service_tier="priority"))[0], 400)
        path, body = upstream.calls[0]
        self.assertEqual(path, "/v1beta/openai/chat/completions")
        self.assertEqual(proxy.api.child_path, "/v1/chat/completions")
        self.assertEqual(body["max_tokens"], 1024)
        self.assertNotIn("extra_body", body)
        self.assertEqual(body["reasoning_effort"], "medium")
        self.assertFalse(body["stream"])
        self.assertNotIn("max_completion_tokens", body)
        self.assertNotIn("service_tier", body)
        self.assertEqual(body["response_format"], json.loads(chat())["response_format"])
        _, reserve, settle, failed_reserve, failed_settle = self.lines()
        self.assertGreater(reserve["bound"], settle["cost"])
        self.assertEqual(settle["cost"], 900_000)
        self.assertEqual(failed_settle["cost"], failed_reserve["bound"])
        self.assertEqual(failed_settle["status"], "failure:http-503")

    def test_contradictory_reasoning_usage_holds_the_reservation(self):
        model = px.GEMINI_MODELS[0]
        usage = {
            "prompt_tokens": 100,
            "completion_tokens": 40,
            "total_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 61},
        }
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()))
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model))[0], 200)
        _, reserve, settle = self.lines()
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(settle["status"], "usage-unknown")

    def test_an_output_overrun_stops_requests_even_when_it_fits_the_reservation(self):
        model = px.GEMINI_MODELS[0]
        usage = {"prompt_tokens": 100, "completion_tokens": 40, "total_tokens": 1125}
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()))
        ledger = self.ledger()
        proxy = px.Proxy(ledger, upstream, KEY, api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model))[0], 502)
        _, reserve, settle = self.lines()
        self.assertLess(px.gemini_cost(model, usage), reserve["bound"])
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(settle["status"], "failure:output-limit")
        self.assertEqual(proxy.handle(chat(model=model))[0], 402)
        self.assertEqual(len(upstream.calls), 1)
        ledger.close()
        with self.assertRaises(px.CapExceeded):
            self.ledger().reserve(model, 1)

    def test_an_output_overrun_records_a_charge_above_the_reservation(self):
        model = px.GEMINI_MODELS[0]
        usage = {"prompt_tokens": 100, "completion_tokens": 20000, "total_tokens": 20100}
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()))
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model))[0], 502)
        _, reserve, settle = self.lines()
        self.assertGreater(settle["cost"], reserve["bound"])
        self.assertEqual(settle["cost"], px.gemini_cost(model, usage))
        self.assertTrue(settle["overBound"])

    def test_contradictory_reasoning_overrun_trips_durable_stop_and_keeps_reservation(self):
        model = px.GEMINI_MODELS[0]
        usage = {
            "prompt_tokens": 100,
            "completion_tokens": 40,
            "total_tokens": 200,
            "completion_tokens_details": {"reasoning_tokens": 20000},
        }
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()), (200, [], json.dumps(CHAT_REPLY).encode()))
        ledger = self.ledger()
        proxy = px.Proxy(ledger, upstream, KEY, api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model, max_completion_tokens=1024))[0], 502)
        _, reserve, settle = self.lines()
        self.assertEqual(settle["status"], "failure:output-limit")
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(proxy.handle(chat(model=model, max_completion_tokens=1024))[0], 402)
        self.assertEqual(len(upstream.calls), 1)
        ledger.close()
        with self.assertRaises(px.CapExceeded):
            self.ledger().reserve(model, 1)

    def test_completion_overrun_without_total_tokens_trips_durable_stop(self):
        model = px.GEMINI_MODELS[0]
        usage = {"prompt_tokens": 100, "completion_tokens": 2000}
        reply = dict(CHAT_REPLY, model=model, usage=usage)
        upstream = Upstream((200, [], json.dumps(reply).encode()))
        ledger = self.ledger()
        proxy = px.Proxy(ledger, upstream, KEY, api=px.GEMINI)
        self.assertEqual(proxy.handle(chat(model=model, max_completion_tokens=1024))[0], 502)
        _, reserve, settle = self.lines()
        self.assertEqual(settle["status"], "failure:output-limit")
        self.assertEqual(settle["cost"], reserve["bound"])
        self.assertEqual(proxy.handle(chat(model=model, max_completion_tokens=1024))[0], 402)
        self.assertEqual(len(upstream.calls), 1)

    def test_json_escaped_credential_in_upstream_error_is_redacted(self):
        model = px.GEMINI_MODELS[0]
        escaped_key = f"\\u{ord(KEY[0]):04x}{KEY[1:]}"
        raw_error = ('{"error":{"message":"bad key ' + escaped_key + '"}}').encode()
        upstream = Upstream((503, [], raw_error))
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        status, _, body = proxy.handle(chat(model=model))
        self.assertEqual(status, 503)
        decoded = json.loads(body)
        self.assertNotIn(KEY, decoded["error"]["message"])
        self.assertIn("[REDACTED]", decoded["error"]["message"])
        self.assertNotIn(KEY.encode(), body)

    def test_json_escaped_credential_with_unpaired_surrogate_preserves_http_status(self):
        model = px.GEMINI_MODELS[0]
        escaped_key = f"\\u{ord(KEY[0]):04x}{KEY[1:]}"
        raw_error = ('{"error":{"message":"bad key ' + escaped_key + ' \\ud800"}}').encode()
        upstream = Upstream((503, [], raw_error))
        proxy = px.Proxy(self.ledger(), upstream, KEY, api=px.GEMINI)
        status, _, body = proxy.handle(chat(model=model))
        self.assertEqual(status, 503)
        decoded = json.loads(body)
        self.assertNotIn(KEY, decoded["error"]["message"])
        self.assertIn("[REDACTED]", decoded["error"]["message"])
        self.assertNotIn(KEY.encode(), body)


if __name__ == "__main__":
    unittest.main()

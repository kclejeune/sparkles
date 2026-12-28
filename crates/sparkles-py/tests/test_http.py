"""Wire-level tests. Both facades use real sockets, including interrupted replies."""

from __future__ import annotations

import asyncio
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

import pytest
from sparkles import Literal, ParseError, UnsupportedError, Variable
from sparkles.http import (
    AsyncDataset,
    Dataset,
    HttpError,
    QueryOptions,
    UnknownWriteOutcome,
)

OWNER = "718a9ea4-c712-4ccd-be0b-1e5901904bc1"
BRANCH = "c23a89cb-3b0b-4eb1-9be2-6188901506e7"
PREVIEW = "application/vnd.sparkles.update-preview+json"
HEADERS = {
    "Sparkles-Dataset-Id": OWNER,
    "Sparkles-Branch": "work",
    "Sparkles-Branch-Id": BRANCH,
    "Sparkles-Commit": "7",
}
BODY = {
    "dataset": "demo",
    "datasetId": OWNER,
    "branch": "work",
    "committed": True,
    "commit": {
        "seq": 7,
        "ref": "commit:7",
        "parent": 6,
        "generation": "mem",
        "kind": "update",
        "bulk": False,
    },
}
UPLOAD = {
    **BODY,
    "commit": {**BODY["commit"], "kind": "upload", "inserted": 1, "deleted": 0},
    "inputCount": 2,
    "count": 1,
    "tripleCount": 1,
    "quadCount": 1,
}
REFUSAL = {"writeOutcome": "not-committed", "retryable": True, "code": "writer-busy"}
RESULTS = {"Content-Type": "application/sparql-results+json"}
PREFIX = b'{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"a"}},'


@pytest.fixture(scope="module")
def server():
    state = SimpleNamespace()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            assert self.path == "/prefix/api/v1/openapi.json"
            params = lambda *keys: [{"name": key, "in": "query"} for key in keys]
            paths = {
                "/{ds}/update": {
                    "post": {
                        "parameters": params("changes", "receipt"),
                        "requestBody": {
                            "content": {PREVIEW: {}} if state.advertised else {}
                        },
                    }
                },
                "/api/v1/datasets/{ds}/settings/{kind}": {
                    method: {"x-sparkles-kinds": state.kinds}
                    for method in ("put", "delete")
                },
                "/api/v1/datasets/{ds}/upload": {
                    "post": {"parameters": params("receipt", "graph")}
                },
                "/{ds}/sparql": {"post": {"parameters": params("execution")}},
            }
            if state.advertised:
                paths["/api/v1/datasets/{ds}/upload"]["post"]["parameters"].extend(
                    [
                        *params("dryRun", "changes"),
                        {"name": "Sparkles-Dry-Run", "in": "header"},
                    ]
                )
            self.reply(200, {}, {"paths": paths})

        def do_POST(self):
            payload = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            state.calls.append((self.path, self.headers, payload))
            if state.gate:
                state.entered.set()
                assert state.gate.wait(5)
            self.reply(*state.replies.pop(0))

        do_PUT = do_DELETE = do_POST

        def reply(self, status, headers, body):
            data = body if isinstance(body, bytes) else json.dumps(body).encode()
            self.send_response(status)
            headers = {
                "Content-Type": "application/json",
                "Content-Length": str(len(data)),
                **headers,
            }
            for k, v in headers.items():
                if v is None:
                    continue
                for entry in v if isinstance(v, list) else [v]:
                    self.send_header(k, entry)
            self.end_headers()
            self.wfile.write(data)
            if state.stall and data == PREFIX:
                self.connection.settimeout(5)
                if not self.connection.recv(1):
                    state.disconnected.set()

    http = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    state.url = f"http://127.0.0.1:{http.server_port}/prefix"
    worker = threading.Thread(target=http.serve_forever)
    worker.start()
    try:
        yield state
    finally:
        http.shutdown()
        worker.join()
        http.server_close()


@pytest.fixture
def wire(server):
    server.calls, server.replies = [], []
    server.kinds = {"quota": {}}
    server.stall, server.advertised = False, True
    server.disconnected = threading.Event()
    server.gate = None
    server.entered = threading.Event()
    return server


@pytest.fixture(params=["sync", "async"])
def call(request, wire):
    def run(method, *args, **kwargs):
        options = {
            "branch": "main" if method.endswith("quota") else "work",
            "timeout": 3,
            "write_retries": 1,
        }
        if request.param == "sync":
            with Dataset(wire.url, "demo", **options) as ds:
                return getattr(ds, method)(*args, **kwargs)

        async def invoke():
            async with AsyncDataset(wire.url, "demo", **options) as ds:
                return await getattr(ds, method)(*args, **kwargs)

        return asyncio.run(invoke())

    return run


@pytest.mark.parametrize(
    "change",
    [
        {"dataset": "other"},
        {"dataset": "demo@main"},
        {"branch": "foreign"},
        {"branchId": OWNER},
        {"datasetId": BRANCH},
        {"dryRun": True},
        {"dryRun": False},
        {"wouldCommit": False},
        {"outcome": "commit"},
        {"writeOutcome": "unknown"},
        {"code": "timeout"},
        {"committed": 1},
        {"error": "refused"},
        {"retryable": True},
        {"commit": {**BODY["commit"], "ref": "commit:8"}},
        {"commit": {**BODY["commit"], "seq": True}},
        {"commit": {**BODY["commit"], "parent": 1}},
        {"head": 8},
        {"inserted": -1},
        {"validation": {"status": "rejected"}},
        {"precondition": {"status": "failed"}},
        {"commit": UPLOAD["commit"]},
        {"committed": False, "inserted": 1, "deleted": 0},
    ],
)
def test_contradictory_success_never_replayed(wire, call, change):
    wire.replies = [(200, HEADERS, {**BODY, **change}), (200, HEADERS, BODY)]
    with pytest.raises(UnknownWriteOutcome) as error:
        call("update", "INSERT DATA {}")
    assert not error.value.retryable
    assert len(wire.calls) == 1


@pytest.mark.parametrize(
    "headers",
    [
        {"Sparkles-Dry-Run": "true"},
        {"Sparkles-Dry-Run-Outcome": "commit"},
        {"Sparkles-Branch": "main"},
        {"Sparkles-Commit": ["7", "8"]},
        {"Sparkles-Dataset-Id": BRANCH},
        {"Sparkles-Commit": "8"},
        {"Sparkles-Validation": "status=rejected, mode=reject"},
        {"Content-Type": "text/html"},
        {"Content-Length": "8000"},
    ],
)
def test_unverified_upload_headers(wire, call, headers):
    wire.replies = [(201, {**HEADERS, **headers}, UPLOAD)]
    with pytest.raises(UnknownWriteOutcome):
        call("upload", b"<urn:s> <urn:p> <urn:o> .")
    assert len(wire.calls) == 1


@pytest.mark.parametrize("status", [307, 308])
@pytest.mark.parametrize("method", ["update", "upload", "preview_update"])
def test_no_redirects(wire, call, status, method):
    wire.replies = [(status, {"Location": "/replayed"}, {}), (200, HEADERS, BODY)]
    with pytest.raises(HttpError):
        call(method, b"data" if method == "upload" else "INSERT DATA {}")
    assert len(wire.calls) == 1


@pytest.mark.parametrize(
    "headers, body",
    [
        ({}, b""),
        ({}, b"{"),
        ({}, {"retryable": True}),
        ({}, {**REFUSAL, "writeOutcome": "unknown"}),
        ({}, {**REFUSAL, "committed": True}),
        ({}, {**REFUSAL, "retryable": 1}),
        ({}, {**REFUSAL, "code": "cancelled"}),
        ({}, {**REFUSAL, "code": "timeout"}),
        ({}, ["not-committed", True]),
        (
            {},
            b'{"retryable":true,"writeOutcome":"unknown","writeOutcome":"not-committed"}',
        ),
        ({}, {**REFUSAL, "padding": "x" * 65536}),
        ({"Content-Length": "9000"}, REFUSAL),
        ({"Content-Type": "text/plain"}, REFUSAL),
        ({"Content-Type": ["text/plain", "application/json"]}, REFUSAL),
        ({"Sparkles-Commit": "7"}, REFUSAL),
        ({"Sparkles-Head": "7"}, REFUSAL),
        ({"Sparkles-Validation": "status=passed"}, REFUSAL),
        ({}, {**REFUSAL, "status": 200}),
        ({"Sparkles-Dataset-Id": BRANCH}, REFUSAL),
        ({}, {**REFUSAL, "branchId": OWNER}),
        *(
            ({}, {**REFUSAL, key: 1})
            for key in (
                "quadCount",
                "tripleCount",
                "count",
                "inputCount",
                "inserted",
                "deleted",
                "quads",
                "operations",
                "head",
            )
        ),
    ],
)
def test_unverified_refusal_cannot_authorize_replay(wire, call, headers, body):
    wire.replies = [(503, {"Retry-After": "0", **headers}, body), (200, HEADERS, BODY)]
    with pytest.raises(UnknownWriteOutcome):
        call("update", "INSERT DATA {}")
    assert len(wire.calls) == 1


def test_explain_selects_branch_on_native_route(wire, call):
    wire.replies = [(200, {}, {"plan": {"op": "ask"}})]
    assert call("explain", "ASK {}") == {"op": "ask"}
    assert wire.calls[0][0] == "/prefix/api/v1/datasets/demo/sparql/plan?branch=work"


@pytest.mark.parametrize("method", ["update", "upload"])
def test_explicit_refusal_replays_identical_bytes_once(wire, call, method):
    body = UPLOAD if method == "upload" else BODY
    wire.replies = [(503, {"Retry-After": "0"}, REFUSAL), (200, HEADERS, body)]
    result = call(method, b"data" if method == "upload" else "INSERT DATA {}")
    assert result.committed and result.commit == 7 and result.branch == "work"
    first, second = wire.calls
    assert first[2] == second[2]
    expected = (
        "/prefix/api/v1/datasets/demo/upload?receipt=true&branch=work"
        if method == "upload"
        else "/prefix/demo@work/update?receipt=true"
    )
    assert first[0] == second[0] == expected


@pytest.mark.parametrize(
    "wrong", [None, "branch", "dataset", "wouldCommit", "head", "committed", "outcome"]
)
def test_preview_checks_target_and_unchanged_head(wire, call, wrong):
    headers = {
        **HEADERS,
        "Sparkles-Commit": "6",
        "Sparkles-Dry-Run": "true",
        "Sparkles-Dry-Run-Outcome": "commit",
    }
    body = {
        **BODY,
        "branchId": BRANCH,
        "committed": False,
        "dryRun": True,
        "head": 6,
        "wouldCommit": True,
        "graphs": [],
        "outcome": "commit",
        "storage": {"status": "fits"},
    }
    if wrong:
        body[wrong] = {"wouldCommit": False, "committed": True, "head": 5}.get(
            wrong, "other"
        )
    wire.replies = [(200, headers, body)]
    query = 'INSERT DATA { <urn:s> <urn:p> "&update=CLEAR ALL" }'
    if wrong:
        with pytest.raises(HttpError):
            call("preview_update", query, changes=1)
    else:
        result = call("preview_update", query, changes=1)
        assert result.head == 6 and result.commit == 7
    [(path, sent, payload)] = wire.calls
    assert path == "/prefix/demo@work/update?changes=1"
    assert sent["Content-Type"] == PREVIEW
    assert b"&" not in payload and json.loads(payload) == {"previewUpdate": query}


def test_unsupported_never_sends_query_or_preview(wire, call):
    wire.advertised = False
    with pytest.raises(UnsupportedError):
        call("preview_update", "CLEAR ALL")
    with pytest.raises(UnsupportedError):
        call("preview_upload", b"data")
    with pytest.raises(UnsupportedError):
        call("select", "SELECT * {}", options=QueryOptions(at=1))
    assert not wire.calls


def test_sync_stream_failure_is_terminal(wire):
    wire.replies = [(200, RESULTS, PREFIX + b'{"x":')]
    with Dataset(wire.url, "demo") as ds, ds.select("SELECT * {}") as rows:
        assert rows.variables == [Variable("x")]
        assert next(rows)["x"] == Literal("a")
        with pytest.raises(ParseError):
            next(rows)
        assert rows.closed and not ds._active
        with pytest.raises(HttpError):
            next(rows)


def test_async_graph_stream_error(wire):
    wire.replies = [
        (200, {"Content-Type": "application/n-quads"}, b'<urn:s> <urn:p> "a" .\nbad\n')
    ]

    async def run():
        async with (
            AsyncDataset(wire.url, "demo") as ds,
            await ds.construct("CONSTRUCT WHERE { ?s ?p ?o }") as rows,
        ):
            assert (await anext(rows)).object == Literal("a")
            with pytest.raises(ParseError):
                await anext(rows)
            assert rows.closed

    asyncio.run(run())


@pytest.mark.parametrize("mode", ["sync", "async", "cancel"])
def test_early_close_does_not_wait_for_next_row(wire, mode):
    wire.stall = True
    wire.replies = [(200, {**RESULTS, "Content-Length": "10000"}, PREFIX)]

    async def run():
        async with AsyncDataset(wire.url, "demo") as ds:
            async with await ds.select("SELECT * {}") as rows:
                assert (await anext(rows))["x"] == Literal("a")
                if mode == "cancel":
                    task = asyncio.create_task(anext(rows))
                    await asyncio.sleep(0)
                    task.cancel()
                    with pytest.raises(asyncio.CancelledError):
                        await asyncio.wait_for(task, 2)
            assert rows.closed

    if mode == "sync":
        with Dataset(wire.url, "demo") as ds, ds.select("SELECT * {}") as rows:
            assert next(rows)["x"] == Literal("a")
        assert rows.closed
    else:
        asyncio.run(run())
    assert wire.disconnected.wait(2)


def test_generated_adapters_are_current():
    import subprocess
    import sys

    generator = Path(__file__).resolve().parents[1] / "generate_http.py"
    if generator.exists():
        subprocess.run([sys.executable, str(generator), "--check"], check=True)


def test_noop_uses_prior_commit_without_recounting(wire, call):
    previous = {**BODY["commit"], "inserted": 12}
    wire.replies = [(200, HEADERS, {**BODY, "committed": False, "commit": previous})]
    result = call("update", "INSERT DATA {}")
    assert not result.committed and result.commit == 7 and result.inserted is None


def test_recreated_branch_is_unknown(wire):
    changed = "aedbbffd-a2eb-47cd-8589-18f12fd1e581"
    wire.replies = [
        (200, HEADERS, BODY),
        (200, {**HEADERS, "Sparkles-Branch-Id": changed}, BODY),
    ]
    with Dataset(wire.url, "demo", branch="work", write_retries=2) as ds:
        assert ds.update("INSERT DATA {}").committed
        with pytest.raises(UnknownWriteOutcome):
            ds.update("INSERT DATA {}")
    assert len(wire.calls) == 2


def test_quota_requires_the_advertised_settings_kind(wire, call):
    wire.kinds = {"describe": {}}
    with pytest.raises(UnsupportedError):
        call("set_quota", 100)
    assert not wire.calls


def test_quota_mutations_verify_effective_setting(wire, call):
    quota = {
        "dataset": "demo",
        "maxBytes": 100,
        "defaultMaxBytes": None,
        "source": "dataset",
        "usedBytes": 50,
    }
    reset = {**quota, "maxBytes": None, "source": "default"}
    wire.replies = [(200, {}, quota), (200, {}, reset), (200, {}, quota)]
    assert call("set_quota", 100) == quota
    assert call("reset_quota") == reset
    with pytest.raises(UnknownWriteOutcome):
        call("set_quota", 101)
    assert [path for path, _, _ in wire.calls] == [
        "/prefix/api/v1/datasets/demo/settings/quota"
    ] * 3
    assert json.loads(wire.calls[0][2]) == {"maxBytes": 100}
    assert wire.calls[1][2] == b""


@pytest.mark.parametrize(
    "marker, kind", [("true", "upload"), ("false", "upload"), ("true", "update")]
)
def test_upload_preview_is_explicit_and_verifies_response(wire, call, marker, kind):
    headers = {
        **HEADERS,
        "Sparkles-Commit": "6",
        "Sparkles-Dry-Run": marker,
        "Sparkles-Dry-Run-Outcome": "commit",
    }
    body = {
        **BODY,
        "commit": {**UPLOAD["commit"], "kind": kind},
        "branchId": BRANCH,
        "committed": False,
        "dryRun": True,
        "head": 6,
        "wouldCommit": True,
        "graphs": [],
        "outcome": "commit",
        "storage": {"status": "fits"},
    }
    wire.replies = [(200, headers, body)]
    if marker == "true" and kind == "upload":
        assert call("preview_upload", b"data").head == 6
    else:
        with pytest.raises(HttpError):
            call("preview_upload", b"data")
    [(path, sent, payload)] = wire.calls
    assert path == "/prefix/api/v1/datasets/demo/upload?dryRun=true&branch=work"
    assert sent["Sparkles-Dry-Run"] == "true" and b"data" in payload


def test_cancel_sent_write_settles_receipt_once(wire):
    wire.gate = threading.Event()
    wire.replies = [(200, HEADERS, BODY)]

    async def run():
        async with AsyncDataset(wire.url, "demo", branch="work") as ds:
            task = asyncio.create_task(ds.update("INSERT DATA {}"))
            assert await asyncio.to_thread(wire.entered.wait, 5)
            task.cancel()
            await asyncio.sleep(0)
            task.cancel()
            wire.gate.set()
            assert (await task).commit == 7
            assert not getattr(task, "cancelling", lambda: 0)()

    asyncio.run(run())
    assert len(wire.calls) == 1


def test_branch_admin_does_not_silently_read_main(wire, call):
    for name in ("schema", "history", "stats", "describe_settings"):
        with pytest.raises(UnsupportedError):
            call(name)
    assert not wire.calls


def test_missing_branch_id_cannot_verify_non_main_write(wire, call):
    headers = dict(HEADERS)
    del headers["Sparkles-Branch-Id"]
    wire.replies = [(200, headers, BODY)]
    with pytest.raises(UnknownWriteOutcome):
        call("update", "INSERT DATA {}")
    assert len(wire.calls) == 1


@pytest.mark.parametrize(
    "change",
    [
        {"commit": BODY["commit"]},
        {"commit": {**UPLOAD["commit"], "inserted": 2}},
        {"commit": {**UPLOAD["commit"], "deleted": 1}},
        {"committed": False},
        {"count": 0},
        {"tripleCount": 2},
        {"quadCount": 2},
        {"inputCount": 0},
        {"validation": {"status": "rejected"}},
    ],
)
def test_contradictory_upload_is_unknown(wire, call, change):
    wire.replies = [(200, HEADERS, {**UPLOAD, **change})]
    with pytest.raises(UnknownWriteOutcome):
        call("upload", b"data")
    assert len(wire.calls) == 1


def test_zero_net_update_preserves_operation_counts(wire, call):
    previous = {**UPLOAD["commit"], "inserted": 12}
    wire.replies = [
        (
            200,
            HEADERS,
            {
                **BODY,
                "committed": False,
                "commit": previous,
                "inserted": 1,
                "deleted": 1,
                "operations": 2,
            },
        ),
        (
            200,
            HEADERS,
            {
                **UPLOAD,
                "committed": False,
                "commit": BODY["commit"],
                "count": 0,
                "quadCount": 0,
                "tripleCount": 0,
            },
        ),
    ]
    quad = "<urn:s> <urn:p> <urn:o> ."
    result = call("update", f"INSERT DATA {{ {quad} }}; DELETE DATA {{ {quad} }}")
    assert not result.committed and result.inserted == result.deleted == 1
    duplicate = call("upload", quad.encode())
    assert not duplicate.committed and duplicate.count == 0


@pytest.mark.parametrize("mode", ["sync", "async"])
def test_owner_close_between_rows_fails_stream(wire, mode):
    wire.stall = True
    wire.replies = [(200, {**RESULTS, "Content-Length": "10000"}, PREFIX)]

    async def run():
        async with AsyncDataset(wire.url, "demo") as ds:
            async with await ds.select("SELECT * {}") as rows:
                assert (await anext(rows))["x"] == Literal("a")
                await ds.aclose()
                with pytest.raises(HttpError, match="dataset closed"):
                    await anext(rows)

    if mode == "sync":
        with Dataset(wire.url, "demo") as ds, ds.select("SELECT * {}") as rows:
            assert next(rows)["x"] == Literal("a")
            ds.close()
            with pytest.raises(HttpError, match="dataset closed"):
                next(rows)
    else:
        asyncio.run(run())
    assert wire.disconnected.wait(2)


@pytest.mark.parametrize("length", [None, "bogus", ["1", "1"]])
def test_query_requires_unambiguous_framing(wire, call, length):
    wire.replies = [
        (200, {"Content-Type": "application/n-quads", "Content-Length": length}, b"")
    ]
    with pytest.raises(HttpError):
        call("construct", "CONSTRUCT WHERE { ?s ?p ?o }")


def test_chunked_graph_and_explicit_rows_close(wire):
    statement = b'<urn:s> <urn:p> "a" .\n'
    chunked = b"%x\r\n%s\r\n0\r\n\r\n" % (len(statement), statement)
    headers = {
        "Content-Type": "application/n-quads",
        "Content-Length": None,
        "Transfer-Encoding": "chunked",
    }
    wire.replies = [(200, headers, chunked), (200, headers, chunked)]
    with Dataset(wire.url, "demo") as ds:
        query = "CONSTRUCT WHERE { ?s ?p ?o }"
        with ds.construct(query) as rows:
            assert [row.object for row in rows] == [Literal("a")]
        rows = ds.construct(query)
        rows.close()
        ds.close()
        with pytest.raises(StopIteration):
            next(rows)


def test_query_budget_and_describe_options() -> None:
    assert QueryOptions(
        max_rows_produced=40,
        memory_mb=16,
        max_result_mb=3,
        no_cache=True,
        describe="scbd",
        describe_reifiers=False,
        describe_labels=True,
        describe_max_triples=12,
        describe_max_depth=2,
    ).params() == {
        "max-rows-produced": "40",
        "memory-mb": "16",
        "max-result-mb": "3",
        "nocache": "true",
        "describe": "scbd",
        "describe-reifiers": "false",
        "describe-labels": "true",
        "describe-max-triples": "12",
        "describe-max-depth": "2",
    }

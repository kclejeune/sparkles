"""Offline SERVICE policy and federation tests, including rdflib 7.6.0's mock cases."""

from __future__ import annotations

import asyncio
import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs

import pytest
from conftest import optional_dependency
from sparkles import Dataset, PermissionDeniedError, ServiceError, aio

rdflib = optional_dependency("rdflib")

from rdflib.plugins.sparql import prepareQuery
from sparkles.rdflib import SparklesStore

LOCAL = {
    "allow_service": True,
    "service_allowlist": ["127.0.0.1"],
    "allow_private_service": True,
}


@pytest.fixture
def endpoint() -> Iterator[tuple[str, list[str]]]:
    requests: list[str] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            requests.append(self.path)
            self.send_error(405)

        def do_POST(self) -> None:
            data = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append(parse_qs(data.decode())["query"][0])
            if self.path == "/error":
                self.send_error(503)
                return
            if self.path == "/redirect":
                self.send_response(307)
                self.send_header("Location", f"http://localhost:{server.server_port}/")
                self.end_headers()
                return
            # Adapted from test_with_mock in rdflib 7.6.0, test/test_sparql/test_service.py.
            # See rdflib_upstream/LICENSE.
            values = [
                {"type": "uri", "value": "http://example.org/uri"},
                {"type": "literal", "value": "literal without type or lang"},
                {"type": "literal", "value": "literal with lang", "xml:lang": "en"},
                {
                    "type": "typed-literal",
                    "value": "legacy",
                    "datatype": str(rdflib.XSD.string),
                },
                {
                    "type": "literal",
                    "value": "typed",
                    "datatype": str(rdflib.XSD.string),
                },
                {"type": "bnode", "value": "ohci6Te6aidooNgo"},
            ]
            if self.path == "/invalid":
                values = [{"type": "invalid-type"}]
            response = {
                "head": {"vars": ["var"]},
                "results": {"bindings": [{"var": v} for v in values]},
            }
            body = json.dumps(response).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/sparql-results+json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args: object) -> None:
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.02,))
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", requests
        finally:
            server.shutdown()
            thread.join()


def query(url: str, silent: bool = False) -> str:
    return f"""PREFIX ex: <http://example.org/>
        SELECT ?var WHERE {{ SERVICE {"SILENT" if silent else ""} <{url}> {{ ex:s ex:p ?var }} }}"""


@pytest.mark.parametrize("silent", [False, True])
def test_service_off_by_default_and_on_fallback(endpoint, silent: bool) -> None:
    url, requests = endpoint
    text = query(url, silent)
    allowed = Dataset(**LOCAL)
    for reader in (Dataset(), rdflib.Graph(store=SparklesStore(dataset=allowed))):
        with pytest.raises(ServiceError):
            reader.query(text)
    with pytest.raises(ServiceError):
        allowed.query(text, allow_service=False)
    for store in (SparklesStore(), SparklesStore(**LOCAL)):
        graph = rdflib.Graph(store=store)
        with pytest.raises(ServiceError):
            graph.query(prepareQuery(text))
        with pytest.raises(ServiceError):
            graph.query(text, initBindings={"unused": rdflib.URIRef("relative")})
    assert requests == []


@pytest.mark.parametrize("silent", [False, True])
def test_service_outbound_policy(endpoint, silent: bool) -> None:
    url, requests = endpoint
    for host, private in [("127.0.0.1", False), ("localhost", True)]:
        options = {
            "allow_service": True,
            "service_allowlist": [host],
            "allow_private_service": private,
        }
        for reader in (
            Dataset(**options),
            rdflib.Graph(store=SparklesStore(**options)),
        ):
            with pytest.raises(PermissionDeniedError):
                reader.query(query(url, silent))
    with pytest.raises(PermissionDeniedError):
        Dataset(**LOCAL).query(query(url.replace("127.0.0.1", "localhost"), silent))
    with pytest.raises(PermissionDeniedError):
        Dataset(**LOCAL).query(query(url, silent), allow_private_service=False)
    with pytest.raises(ServiceError):
        Dataset(**LOCAL).query(query(url, silent), service_allowlist=[])
    with pytest.raises(ValueError, match="subset"):
        Dataset(service_allowlist=["localhost"]).query(query(url), **LOCAL)
    assert requests == []
    with pytest.raises(PermissionDeniedError):
        Dataset(**LOCAL).query(query(url + "/redirect", silent))
    assert len(requests) == 1


@pytest.mark.parametrize(
    "entry", ["http://localhost", "127.0.0.0/8", "localhost:80", ""]
)
def test_invalid_allowlist(entry: str) -> None:
    with pytest.raises(ValueError):
        Dataset(service_allowlist=[entry])


@pytest.mark.parametrize("silent", [False, True])
def test_with_mock(endpoint, silent: bool) -> None:
    url, requests = endpoint
    graph = rdflib.Graph(store=SparklesStore(**LOCAL))
    result = graph.query(query(url, silent))
    terms = [row.var for row in result]
    assert terms[:5] == [
        rdflib.URIRef("http://example.org/uri"),
        rdflib.Literal("literal without type or lang"),
        rdflib.Literal("literal with lang", lang="en"),
        rdflib.Literal("legacy"),
        rdflib.Literal("typed"),
    ]
    assert len(terms) == 6 and isinstance(terms[-1], rdflib.BNode)
    assert len(requests) == 1 and "http://example.org/p" in requests[0]


@pytest.mark.parametrize("path", ["/invalid", "/error"])
def test_service_failure_and_silent_identity(endpoint, path: str) -> None:
    url, requests = endpoint
    graph = rdflib.Graph(store=SparklesStore(**LOCAL))
    with pytest.raises(ServiceError):
        list(graph.query(query(url + path)))
    text = f'SELECT * {{ VALUES ?local {{ "kept" }} SERVICE SILENT <{url}{path}> {{ ?s ?p ?var }} }}'
    assert graph.query(text).bindings == [
        {rdflib.Variable("local"): rdflib.Literal("kept")}
    ]
    assert len(requests) == 2


def test_correlated_service_in_transaction(endpoint) -> None:
    url, requests = endpoint
    graph = rdflib.Graph(store=SparklesStore(autocommit=False, **LOCAL))
    graph.add(
        (
            rdflib.URIRef("urn:local"),
            rdflib.URIRef("urn:bind"),
            rdflib.URIRef("urn:key"),
        )
    )
    try:
        text = f"""SELECT ?key ?var WHERE {{
            <urn:local> <urn:bind> ?key .
            SERVICE <loop:{url}> {{ ?key <urn:p> ?var }}
        }}"""
        rows = list(graph.query(text))
        assert len(rows) == 6 and all(r.key == rdflib.URIRef("urn:key") for r in rows)
        assert len(requests) == 1 and "<urn:key>" in requests[0]
    finally:
        graph.rollback()


def test_query_defaults_and_overrides(endpoint, tmp_path: Path) -> None:
    url, requests = endpoint
    text = query(url)
    ds = Dataset()
    assert len(list(ds.query(text, **LOCAL))) == 6
    with pytest.raises(ServiceError):
        ds.query(text)
    for ds in (Dataset.memory(**LOCAL), Dataset.open(tmp_path / "db", **LOCAL)):
        with ds:
            assert len(list(ds.select(text))) == 6
            assert len(list(ds.prepare(text).query())) == 6
            assert len(list(ds.select_cursor(text))) == 6
            with ds.transaction() as tx:
                assert len(list(tx.query(text))) == 6
    assert len(requests) == 9


def test_async_service(endpoint) -> None:
    url, requests = endpoint

    async def run() -> None:
        async with aio.Dataset(**LOCAL) as ds:
            assert len(list(await ds.query(query(url)))) == 6
            with pytest.raises(ServiceError):
                await ds.query(query(url), allow_service=False)

    asyncio.run(run())
    assert len(requests) == 1


def test_service_cache_respects_policy(endpoint) -> None:
    url, requests = endpoint
    ds = Dataset(**LOCAL)
    text = query("cache:" + url)
    assert len(list(ds.query(text))) == 6
    with pytest.raises(PermissionDeniedError):
        ds.query(text, allow_private_service=False)
    assert len(requests) == 1


def test_allowlist_and_private_opt_in_are_independent(endpoint) -> None:
    url, requests = endpoint
    ds = Dataset(allow_service=True)
    for target in (url, url.replace("127.0.0.1", "localhost")):
        with pytest.raises(PermissionDeniedError):
            ds.query(query(target))
    assert not requests
    hosts = ["localhost"]
    store = SparklesStore(
        allow_service=True, service_allowlist=hosts, allow_private_service=True
    )
    hosts.append("127.0.0.1")
    with pytest.raises(PermissionDeniedError):
        rdflib.Graph(store=store).query(query(url))
    assert not requests

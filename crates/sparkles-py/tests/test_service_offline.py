"""Exercise rdflib's ten DBpedia cases against a loopback SPARQL endpoint."""

from __future__ import annotations

import re
import threading
from collections import Counter
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit

import pytest
import service_queries as queries
from conftest import optional_dependency
from sparkles import Dataset

optional_dependency("rdflib")

from rdflib import BNode, Graph, Literal, URIRef
from sparkles.rdflib import SparklesStore

DE = URIRef("http://de.dbpedia.org/resource/John_Lilburne")
GLOBAL = URIRef("https://global.dbpedia.org/id/4t6Fk")
BIRTHS = URIRef("http://dbpedia.org/resource/Category:1614_births")
LEVELLERS = URIRef("http://dbpedia.org/resource/Category:Levellers")
CAPTION = Literal("John Lilburne", lang="en")

# The two categories and two aliases form four candidate rows. The outer
# BIND, local pattern and VALUES must each select their own subset.
DATA = f"""
    @prefix owl: <http://www.w3.org/2002/07/owl#> .
    <http://dbpedia.org/resource/John_Lilburne>
        owl:sameAs <{DE}>, <{GLOBAL}> ;
        <http://dbpedia.org/property/caption> "John Lilburne"@en ;
        <http://purl.org/dc/terms/subject> <{BIRTHS}>, <{LEVELLERS}> .
    [] owl:sameAs <urn:a> .
    [] owl:sameAs <urn:b> .
    [] owl:sameAs <urn:c> .
"""


@pytest.fixture
def run_service(request):
    # Evaluate the actual subquery, including any bindings Sparkles sends.
    # The endpoint's own dataset has outbound SERVICE disabled.
    remote = Dataset()
    remote.load(DATA, "turtle")
    requests = []
    status = getattr(request, "param", 200)

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            data = self.rfile.read(int(self.headers["Content-Length"]))
            self.respond(parse_qs(data.decode()))

        def do_GET(self):
            self.respond(parse_qs(urlsplit(self.path).query))

        def respond(self, params):
            if len(params.get("query", [])) != 1:
                self.send_error(400)
                return
            query = params["query"][0]
            path = urlsplit(self.path).path
            requests.append((self.command, path, query))
            if path == "/redirect":
                self.send_response(301)
                self.send_header("Location", "/sparql")
                self.end_headers()
                return
            if path != "/sparql" or status != 200:
                self.send_error(status if path == "/sparql" else 404)
                return
            fmt = "xml" if self.command == "GET" else "json"
            body = remote.select(query).serialize(format=fmt)
            self.send_response(200)
            self.send_header("Content-Type", f"application/sparql-results+{fmt}")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.02,))
        store = SparklesStore(
            allow_service=True,
            service_allowlist=["127.0.0.1"],
            allow_private_service=True,
        )
        graph = Graph(store=store)

        def run(text, *, update=None):
            if update:
                graph.update(update)
            # Replace only the SERVICE IRI. DBpedia resource IRIs are data.
            url = f"http://127.0.0.1:{server.server_port}"
            text, count = re.subn(
                r"<(https?)://dbpedia\.org/sparql>",
                lambda m: f"<{url}/{'redirect' if m[1] == 'http' else 'sparql'}>",
                text,
                flags=re.I,
            )
            assert count == 1
            rows = list(graph.query(text))
            if "/redirect>" in text:
                assert len(requests) == 2
                assert requests[0][:2] == ("POST", "/redirect")
                assert requests[1] == ("GET", "/sparql", requests[0][2])
            else:
                assert len(requests) == 1
                assert requests[0][:2] == ("POST", "/sparql")
            return rows

        thread.start()
        try:
            yield run
        finally:
            server.shutdown()
            thread.join()
            graph.close()
            remote.close()


def test_service(run_service):
    rows = run_service(queries.SERVICE)
    assert len(rows) == 2
    assert all(isinstance(r.p, URIRef) and r.o is not None for r in rows)


def test_service_with_bind(run_service):
    assert Counter(run_service(queries.SERVICE_WITH_BIND)) == Counter(
        [(DE, CAPTION, BIRTHS), (GLOBAL, CAPTION, BIRTHS)]
    )


def test_service_with_bound_solutions(run_service):
    rows = run_service(queries.SERVICE_WITH_BOUND_SOLUTIONS, update=queries.BOUND_DATA)
    assert rows == [(DE, CAPTION, BIRTHS)]


def test_service_with_values(run_service):
    assert Counter(run_service(queries.SERVICE_WITH_VALUES)) == Counter(
        [(DE, CAPTION, BIRTHS), (GLOBAL, CAPTION, LEVELLERS)]
    )


@pytest.mark.parametrize(
    "text",
    [
        pytest.param(queries.SERVICE_WITH_IMPLICIT_SELECT, id="implicit_select"),
        pytest.param(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_PREFIX, id="prefix"),
        pytest.param(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_BASE, id="base"),
    ],
)
def test_service_with_implicit_select(run_service, text):
    assert Counter(run_service(text)) == Counter(
        (URIRef("http://example.org/a"), URIRef("http://example.org/b"), Literal(n))
        for n in (1, 2)
    )


def test_service_with_implicit_select_and_allcaps(run_service):
    rows = run_service(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_ALLCAPS)
    assert len(rows) == 3
    assert any(isinstance(r.s, BNode) for r in rows)


def test_simple_not_null(run_service):
    assert [r.o for r in run_service(queries.SIMPLE_NOT_NULL)] == [Literal("c")]


def test_service_node_types(run_service):
    # RDF 1.1 makes xsd:string equivalent to a plain string. Sparkles
    # returns both as plain rdflib literals and preserves duplicate rows.
    assert Counter(r.o for r in run_service(queries.SERVICE_NODE_TYPES)) == Counter(
        [
            URIRef("http://example.org/URI"),
            Literal("Simple Literal"),
            Literal("String Literal"),
            Literal("String Language", lang="en"),
            Literal("String Language", lang="en"),
        ]
    )


@pytest.mark.parametrize("run_service", [503], indirect=True)
def test_service_silent_after_redirect(run_service):
    rows = run_service("""
        SELECT ?local ?o WHERE {
            VALUES ?local { "kept" }
            SERVICE SILENT <http://dbpedia.org/sparql> { ?s ?p ?o }
        }
    """)
    assert rows == [(Literal("kept"), None)]

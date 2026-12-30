"""Jena's syntaxes (TriX, RDF Thrift, RDF Protobuf, RDF/JSON), CSV and TSV tables, and
the DESCRIBE options of queries and transactions."""

from __future__ import annotations

import asyncio
import contextlib
import gzip
import io
import os
import signal
import subprocess
import sys
import textwrap
import time
from collections.abc import Callable
from concurrent.futures import Future, ThreadPoolExecutor
from pathlib import Path
from typing import Any

import pytest
from conftest import temp_env

import sparkles
from sparkles import Dataset, RdfFormat, aio

TRIG = """@prefix ex: <http://example.org/> .
ex:a ex:p 1 ; ex:q "x"@en .
ex:g { ex:b ex:p ex:c }
"""


def sample() -> Dataset:
    ds = Dataset()
    ds.load(TRIG, "trig")
    return ds


def test_jena_formats_are_formats() -> None:
    assert RdfFormat.from_extension("trix") == RdfFormat.TRIX
    assert RdfFormat.from_extension(".rt") == RdfFormat.RDF_THRIFT
    assert RdfFormat.from_extension("rpb") == RdfFormat.RDF_PROTOBUF
    assert RdfFormat.from_extension("rj") == RdfFormat.RDF_JSON
    assert RdfFormat.from_media_type("application/rdf+thrift") == RdfFormat.RDF_THRIFT
    assert RdfFormat.TRIX.supports_datasets and not RdfFormat.RDF_JSON.supports_datasets
    assert RdfFormat.RDF_JSON.media_type == "application/rdf+json"
    assert repr(RdfFormat.RDF_PROTOBUF) == "RdfFormat.RDF_PROTOBUF"
    assert str(RdfFormat.TRIX) == "TriX"


@pytest.mark.parametrize(
    "fmt", [RdfFormat.TRIX, RdfFormat.RDF_THRIFT, RdfFormat.RDF_PROTOBUF, "trix", "rt", "rpb"]
)
def test_quad_syntaxes_round_trip(fmt: RdfFormat | str, tmp_path: Path) -> None:
    ds = sample()
    data = ds.dump(format=fmt)
    assert isinstance(data, bytes)
    back = Dataset()
    assert back.load(data, fmt) == 3
    assert len(back) == 3
    assert sorted(map(str, back)) == sorted(map(str, ds))
    # parse and serialize too
    quads = list(sparkles.parse(data, fmt))
    assert len(quads) == 3
    again = sparkles.serialize(quads, format=fmt)
    assert len(list(sparkles.parse(again, fmt))) == 3


def test_files_by_extension_and_compression(tmp_path: Path) -> None:
    ds = sample()
    for name in ["d.trix", "d.rt.gz", "d.rpb.zst"]:
        path = tmp_path / name
        ds.dump(path)
        back = Dataset()
        assert back.load(path=path) == 3, name
        assert back.load_files([path]) == 0, name
        assert set(sparkles.parse(path=path)) == set(ds), name
    raw = gzip.decompress((tmp_path / "d.rt.gz").read_bytes())
    assert raw == ds.dump(format=RdfFormat.RDF_THRIFT)


def test_rdf_json_holds_the_default_graph() -> None:
    ds = sample()
    rj = ds.dump(format=RdfFormat.RDF_JSON)
    assert b'"http://example.org/a"' in rj and b"http://example.org/b" not in rj
    back = Dataset()
    assert back.load(rj, "rj", to_graph="http://example.org/h") == 2
    assert len(list(back.quads_for_pattern(graph_name="http://example.org/h"))) == 2
    # a file object is read too
    assert Dataset().load(io.BytesIO(rj), RdfFormat.RDF_JSON) == 2
    with pytest.raises(sparkles.SparklesError):
        sparkles.serialize(list(ds), format=RdfFormat.RDF_JSON)


class Chunks(io.RawIOBase):
    """A binary file object that hands out its data in small pieces."""

    def __init__(self, data: bytes, size: int = 256) -> None:
        self.data = data
        self.size = size
        self.pos = 0

    def readable(self) -> bool:
        return True

    def read(self, n: int = -1) -> bytes:
        chunk = self.data[self.pos : self.pos + min(self.size, n if n >= 0 else self.size)]
        self.pos += len(chunk)
        return chunk


def big(n: int) -> Dataset:
    ds = Dataset()
    nt = "".join(
        f'<http://ex.org/s{i}> <http://ex.org/p> "a literal of some length, number {i}" .\n'
        for i in range(n)
    )
    ds.load(nt, "nt")
    return ds


@pytest.mark.parametrize("fmt", [RdfFormat.RDF_THRIFT, RdfFormat.RDF_PROTOBUF, RdfFormat.TRIX])
def test_jena_syntaxes_stream(fmt: RdfFormat) -> None:
    data = big(5000).dump(format=fmt)
    src = Chunks(data)
    it = sparkles.parse(src, fmt)
    next(it)
    # the first quads come before the input has been read to the end
    assert src.pos < len(data)
    assert len(list(it)) == 4999
    # a file object loads in one transaction as it is read
    assert Dataset().load(Chunks(data), fmt) == 5000


def test_a_broken_stream_fails_while_it_is_read() -> None:
    data = big(2000).dump(format=RdfFormat.RDF_THRIFT)
    it = sparkles.parse(data[: len(data) // 2], RdfFormat.RDF_THRIFT)
    with pytest.raises(sparkles.RdfSyntaxError, match="Thrift"):
        list(it)


def test_large_jena_inputs_are_not_held_in_memory(tmp_path: Path) -> None:
    """A parse of a large RDF Thrift file keeps its memory flat, and a load of the path
    reads the file in place with no temporary copy."""
    n = 400_000
    path = tmp_path / "big.rt"
    big(n).dump(path)
    nquads = len(big(1000).dump(format="nq")) * n // 1000
    spool = tmp_path / "spool"
    spool.mkdir()
    script = textwrap.dedent(
        f"""
        import sys
        import sparkles

        def peak():
            if sys.platform == "win32":
                return 0
            import resource
            r = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
            return r if sys.platform == "darwin" else r * 1024

        sparkles.Dataset().load('<http://e/a> <http://e/b> <http://e/c> .', "nt")
        before = peak()
        count = sum(1 for _ in sparkles.parse(path={str(path)!r}))
        grew = peak() - before
        ds = sparkles.Dataset()
        loaded = ds.load(path={str(path)!r})
        print(count, grew, loaded, len(ds))
        """
    )
    env = dict(os.environ, PYTHONPATH=os.pathsep.join(sys.path), **temp_env(spool))
    out = subprocess.run(
        [sys.executable, "-c", script], env=env, capture_output=True, text=True, check=True
    ).stdout.split()
    count, grew, loaded, size = map(int, out)
    assert count == n and loaded == n and size == n
    # the old reading held the whole input and its N-Quads; a stream holds a pipe's worth
    if sys.platform != "win32":
        assert grew < nquads // 4, (grew, nquads)
    assert list(spool.iterdir()) == []


def test_a_broken_document_names_the_syntax() -> None:
    with pytest.raises(sparkles.SparklesError, match="TriX"):
        Dataset().load("<trix><graph>", "trix")


def test_shapes_are_not_read_in_jena_syntaxes() -> None:
    with pytest.raises(ValueError, match="shapes"):
        sample().validation.shacl("", format="trix")


def test_file_iris_resolve_relative_references(tmp_path: Path) -> None:
    folder = tmp_path / "RDF [#100%] café"
    folder.mkdir()
    ttl = folder / "a b.ttl"
    ttl.write_text("<> <p> <o> .")
    base = ttl.resolve().as_uri()
    ds = Dataset()
    assert ds.load_files([ttl]) == 1
    assert ds.ask(f"ASK {{ <{base}> <{folder.resolve().as_uri()}/p> ?o }}")
    assert list(sparkles.parse(path=ttl, format="ttl")) == list(ds)
    assert ds.load(path=ttl, base_iri="https://example.org/") == 1
    assert ds.ask("ASK { <https://example.org/> <https://example.org/p> ?o }")

    csv = folder / "a b.csv"
    csv.write_text("id\n7\n")
    assert ds.load(path=csv) == 1
    assert ds.ask(f'ASK {{ ?s <{csv.resolve().as_uri()}#id> "7" }}')
    meta = folder / "a b.csv-metadata.json"
    meta.write_text(
        '{"@context":"http://www.w3.org/ns/csvw","url":"a%20b.csv",'
        '"tableSchema":{"aboutUrl":"#person{id}","columns":[{"name":"id","propertyUrl":"#code"}]}}'
    )
    assert ds.load(path=csv) == 1
    assert ds.ask(f'ASK {{ <{csv.resolve().as_uri()}#person7> ?p "7" }}')

    rq = folder / "a b.rq"
    rq.write_text("CONSTRUCT { <> <p> ?id } WHERE {}")
    assert ds.load(path=csv, template=rq) == 1
    assert ds.ask(f'ASK {{ <{rq.resolve().as_uri()}> ?p "7" }}')

    trix = folder / "a b.trix"
    trix.write_text(
        '<trix xmlns="http://www.w3.org/2004/03/trix/trix-1/">'
        "<graph><triple><uri></uri><uri>p</uri><uri>o</uri></triple></graph>"
        "</trix>"
    )
    trix_base = trix.resolve().as_uri()
    trix_ds = Dataset()
    assert trix_ds.load(path=trix) == 1
    assert trix_ds.ask(
        f"ASK {{ <{trix_base}> <{folder.resolve().as_uri()}/p> <{folder.resolve().as_uri()}/o> }}"
    )
    assert list(sparkles.parse(path=trix, format="trix")) == list(trix_ds)
    assert trix_ds.load(path=trix, base_iri="https://example.org/") == 1
    assert trix_ds.ask("ASK { <https://example.org/> <https://example.org/p> <https://example.org/o> }")


def test_unknown_rdf_extension_preserves_error_code(tmp_path: Path) -> None:
    bad = tmp_path / "data.unknown"
    bad.write_text("<> <p> <o> .")
    with pytest.raises(sparkles.InvalidInputError, match="cannot determine RDF format") as exc:
        Dataset().load(path=bad)
    assert exc.value.code == "invalid"


@pytest.mark.skipif(sys.platform != "linux", reason="uses /proc/self/fd for an unlinked file")
def test_unlinked_proc_fd_uses_absolute_file_url() -> None:
    import tempfile

    with tempfile.TemporaryFile() as fh:
        fh.write(b"<> <p> <o> .")
        fh.flush()
        fd_path = Path(f"/proc/self/fd/{fh.fileno()}")
        assert fd_path.exists()
        with pytest.raises(FileNotFoundError):
            fd_path.resolve(strict=True)
        ds = Dataset()
        assert ds.load(path=fd_path, format="ttl") == 1
        base = f"file:///proc/self/fd/{fh.fileno()}"
        assert ds.ask(f"ASK {{ <{base}> <file:///proc/self/fd/p> <file:///proc/self/fd/o> }}")
        assert list(sparkles.parse(path=fd_path, format="ttl")) == list(ds)
        assert ds.load(path=fd_path, format="ttl", base_iri="https://example.org/") == 1
        assert ds.ask("ASK { <https://example.org/> <https://example.org/p> <https://example.org/o> }")

    with tempfile.TemporaryFile() as fh:
        fh.write(
            b'<trix xmlns="http://www.w3.org/2004/03/trix/trix-1/">'
            b"<graph><triple><uri></uri><uri>p</uri><uri>o</uri></triple></graph>"
            b"</trix>"
        )
        fh.flush()
        fd_path = Path(f"/proc/self/fd/{fh.fileno()}")
        assert fd_path.exists()
        with pytest.raises(FileNotFoundError):
            fd_path.resolve(strict=True)
        ds = Dataset()
        assert ds.load(path=fd_path, format="trix") == 1
        base = f"file:///proc/self/fd/{fh.fileno()}"
        assert ds.ask(f"ASK {{ <{base}> <file:///proc/self/fd/p> <file:///proc/self/fd/o> }}")
        assert list(sparkles.parse(path=fd_path, format="trix")) == list(ds)
        assert ds.load(path=fd_path, format="trix", base_iri="https://example.org/") == 1
        assert ds.ask("ASK { <https://example.org/> <https://example.org/p> <https://example.org/o> }")


def test_csv_and_tsv_tables(tmp_path: Path) -> None:
    ds = Dataset()
    csv = tmp_path / "people.csv"
    csv.write_text("id,name\n7,Ann\n8,Bob\n")
    assert ds.load(path=csv, base_iri="http://e/", key="id") == 4
    assert ds.ask('ASK { <http://e/7> <http://e/name> "Ann" }')
    # input bytes with a format, into a graph, gzip-compressed
    tsv = gzip.compress(b"id\tname\n9\tCy\n")
    n = ds.load(tsv, "tsv", base_iri="http://e/", key="id", to_graph="http://e/t")
    assert n == 2
    assert ds.ask('ASK { GRAPH <http://e/t> { <http://e/9> <http://e/name> "Cy" } }')
    # a CSVW mapping
    meta = tmp_path / "m.json"
    meta.write_text(
        '{"@context": "http://www.w3.org/ns/csvw", "tableSchema": {'
        '"aboutUrl": "http://e/p/{id}", "columns": ['
        '{"name": "id", "datatype": "integer", "propertyUrl": "http://e/id"},'
        '{"name": "name", "propertyUrl": "http://e/n"}]}}'
    )
    assert ds.load(path=csv, mapping=meta) == 4
    assert ds.ask("ASK { <http://e/p/8> <http://e/id> 8 }")
    # a template
    rq = tmp_path / "t.rq"
    rq.write_text("CONSTRUCT { ?s <http://e/label> ?name } WHERE { BIND(IRI(CONCAT('http://e/x/', ?id)) AS ?s) }")
    assert ds.load(path=csv, template=rq) == 2
    assert ds.ask('ASK { <http://e/x/7> <http://e/label> "Ann" }')
    with pytest.raises(ValueError, match="CSV and TSV"):
        ds.load(TRIG, "trig", key="id")
    with pytest.raises(ValueError, match="CSV and TSV"):
        ds.load(TRIG, "trig", lookup=True)
    with pytest.raises(ValueError, match="lookup needs a template"):
        ds.load(path=csv, base_iri="http://e/", lookup=True)


def lookup_template(tmp_path: Path) -> Path:
    rq = tmp_path / "link.rq"
    rq.write_text("CONSTRUCT { ?c <http://e/related> [ <http://e/value> ?id ] } WHERE { ?c <http://e/code> ?code }")
    return rq


LINKED = 'SELECT DISTINCT ?n { ?c <http://e/code> "A" ; <http://e/related> ?n . ?n <http://e/value> ?id }'


def test_template_lookup_keeps_stored_blank_nodes(tmp_path: Path) -> None:
    ds = Dataset()
    ds.load('_:a <http://e/code> "A" .', "nt")
    rq = lookup_template(tmp_path)
    for n, row in enumerate(["1,A", "2,A"], start=1):
        # each load has fresh nodes of its own, and both link to the stored node
        assert ds.load(f"id,code\n{row}\n", "csv", template=rq, lookup=True) == 2
        assert len(list(ds.query(LINKED))) == n
    # without the lookup the template reads the row alone
    assert ds.load("id,code\n3,A\n", "csv", template=rq) == 0


def test_aio_template_lookup_keeps_stored_blank_nodes(tmp_path: Path) -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.load('_:a <http://e/code> "A" .', "nt")
            rq = lookup_template(tmp_path)
            assert await ds.load("id,code\n1,A\n", "csv", template=rq, lookup=True) == 2
            assert await ds.ask(LINKED.replace("SELECT DISTINCT ?n", "ASK"))

    asyncio.run(run())


def describe_data() -> Dataset:
    ds = Dataset()
    ds.load(
        """@prefix ex: <http://example.org/> .
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
        ex:a ex:knows ex:b ; ex:p [ ex:q 1 ] .
        ex:z ex:knows ex:a .
        ex:b rdfs:label "B" .
        """,
        "ttl",
    )
    return ds


Q = "DESCRIBE <http://example.org/a>"


def count(triples: object) -> int:
    return len(list(triples))  # type: ignore[call-overload]


def test_describe_options_on_queries() -> None:
    ds = describe_data()
    assert count(ds.construct(Q)) == 3
    # incoming triples
    assert count(ds.construct(Q, describe="scbd")) == 4
    assert count(ds.query(Q, describe={"mode": "outgoing"})) == 2
    # labels of linked IRIs, and limits
    assert count(ds.construct(Q, describe={"labels": True})) == 4
    assert count(ds.construct(Q, describe={"max_depth": 1})) == 2
    assert count(ds.construct(Q, describe={"mode": "scbd", "max_triples": 2})) == 2
    assert count(ds.construct(Q, describe={"max_triples": None})) == 3
    with pytest.raises(sparkles.SparklesError):
        ds.construct(Q, describe="everything")
    with pytest.raises(sparkles.SparklesError):
        ds.construct(Q, describe={"colour": "blue"})
    with pytest.raises(TypeError):
        ds.construct(Q, describe=3)  # type: ignore[arg-type]


COPY = "CONSTRUCT { ?resource <urn:copy> ?o } WHERE { ?resource <http://example.org/knows> ?o }"


def test_a_callable_describes_each_resource() -> None:
    ds = describe_data()
    seen: list[object] = []

    def handler(resource: object) -> str:
        seen.append(resource)
        return COPY

    both = "DESCRIBE <http://example.org/a> <http://example.org/z>"
    assert count(ds.construct(both, describe=handler)) == 2
    assert sorted(str(r) for r in seen) == sorted(
        str(sparkles.NamedNode(f"http://example.org/{n}")) for n in "az"
    )
    assert count(ds.query(both, describe={"handler": handler, "max_triples": 1})) == 1
    # the text uses the query's own prefixes
    short = "CONSTRUCT { ?resource ex:copy ?o } WHERE { ?resource ex:knows ?o }"
    prefixes = {"ex": "http://example.org/"}
    assert count(ds.construct(both, prefixes=prefixes, describe=lambda _: short)) == 2
    assert count(ds.graph_cursor(both, describe=handler)) == 2
    with ds.transaction() as tx:
        assert count(tx.query(both, describe=handler)) == 2
    # a thread other than the main one
    with ThreadPoolExecutor(1) as pool:
        assert count(pool.submit(ds.construct, both, describe=handler).result()) == 2


def test_a_describe_callable_that_fails_fails_the_query() -> None:
    ds = describe_data()

    def secret(_: object) -> str:
        raise ValueError("a secret")

    with pytest.raises(sparkles.SparklesError, match="raised ValueError") as raised:
        ds.construct(Q, describe=secret)
    assert "a secret" not in str(raised.value)

    def number(_: object) -> Any:
        return 1

    with pytest.raises(sparkles.SparklesError, match="must return the text"):
        ds.construct(Q, describe=number)
    with pytest.raises(sparkles.SparklesError, match="deterministic CONSTRUCT"):
        ds.construct(Q, describe=lambda _: "SELECT * { ?s ?p ?o }")
    with pytest.raises(sparkles.SparklesError):
        ds.construct(Q, describe={"handler": lambda _: COPY, "mode": "cbd"})
    with pytest.raises(TypeError):
        ds.construct(Q, describe={"handler": 3})
    # a setting is stored with the dataset, which a callable cannot be
    with pytest.raises(TypeError):
        ds.settings.describe.set(lambda _: COPY)  # type: ignore[arg-type]
    # the dataset still answers
    assert count(ds.construct(Q)) == 3


def test_a_describe_callable_cannot_use_its_own_dataset() -> None:
    ds = describe_data()
    other = describe_data()

    def nested(_: object) -> str:
        # the refusal is final although the callable ignores it
        with contextlib.suppress(BaseException):
            ds.query("ASK {}")
        return COPY

    with pytest.raises(sparkles.SparklesError, match="nested operation"):
        ds.construct(Q, describe=nested)
    refused = pytest.raises(sparkles.SparklesError, match="nested operation")
    with ThreadPoolExecutor(1) as pool, refused:
        pool.submit(ds.construct, Q, describe=nested).result()

    def elsewhere(_: object) -> str:
        return COPY if other.query("ASK { ?s ?p ?o }") else "ASK {}"

    assert count(ds.construct(Q, describe=elsewhere)) == 1
    # refused at once, where waiting for the transaction would never end
    refused = pytest.raises(sparkles.SparklesError, match="cannot use a transaction")
    with refused, ds.transaction() as tx:

        def own(_: object) -> str:
            tx.query("ASK {}")
            return COPY

        tx.query(Q, describe=own)
    assert count(ds.construct(Q)) == 3


def test_a_describe_callable_cannot_end_or_keep_its_transaction() -> None:
    ds = describe_data()
    size = len(ds)
    quad = sparkles.Quad(
        sparkles.NamedNode("http://example.org/new"),
        sparkles.NamedNode("http://example.org/p"),
        sparkles.Literal("1"),
    )
    for request in ("query", "commit", "rollback"):
        tx = ds.transaction()
        tx.add(quad)
        refusals: list[BaseException] = []

        def nested(
            _: object,
            tx: Any = tx,
            request: str = request,
            refusals: list[BaseException] = refusals,
        ) -> str:
            try:
                tx.query("ASK {}") if request == "query" else getattr(tx, request)()
            except sparkles.SparklesError as e:
                refusals.append(e)
            return COPY

        # the callable hides the refusal, and the query fails all the same
        with pytest.raises(sparkles.SparklesError, match="cannot use a transaction"):
            tx.query(Q, describe=nested)
        assert len(refusals) == 1
        # the transaction is still open, so this thread cannot write beside it
        with pytest.raises(sparkles.SparklesError):
            ds.add(quad)
        # the failure aborts it although its error was caught
        with pytest.raises(sparkles.SparklesError):
            tx.commit()
        assert len(ds) == size
    with ds.transaction() as tx:
        tx.add(quad)
    assert len(ds) == size + 1


def test_a_describe_callable_cannot_wait_for_another_writer() -> None:
    ds = describe_data()
    other = sparkles.Quad(
        sparkles.NamedNode("urn:s"), sparkles.NamedNode("urn:p"), sparkles.NamedNode("urn:o")
    )
    writes: list[Callable[[], object]] = [
        ds.transaction,
        lambda: ds.add(other),
        lambda: ds.remove(other),
        lambda: ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }"),
        lambda: ds.load("<urn:s> <urn:p> <urn:o> .", format=RdfFormat.TURTLE),
    ]
    with ThreadPoolExecutor(1) as pool:
        for write in writes:
            refused: list[BaseException | None] = []

            def waits(
                _: object,
                write: Callable[[], object] = write,
                refused: list[BaseException | None] = refused,
            ) -> str:
                refused.append(pool.submit(write).exception(timeout=30))
                return COPY

            tx = ds.transaction()
            # the helper's write is refused, and the query goes on without it
            assert count(tx.query(Q, describe=waits)) == 1
            assert isinstance(refused[0], sparkles.ConflictError), refused
            # a write that already waits when the callback starts is refused too
            waiting = pool.submit(write)
            time.sleep(0.2)
            assert not waiting.done()

            def joins(_: object, waiting: Future[object] = waiting) -> str:
                assert isinstance(waiting.exception(timeout=30), sparkles.ConflictError)
                return COPY

            assert count(tx.query(Q, describe=joins)) == 1
            tx.rollback()
        # nothing of the refusals stays, and a waiting write goes on after a transaction
        with ds.transaction() as tx:
            waiting = pool.submit(ds.add, other)
            assert count(tx.query("SELECT * { ?s ?p ?o }")) > 0
        assert waiting.result(timeout=30)
    assert other in ds


def test_a_describe_callable_can_wait_for_a_historical_read() -> None:
    ds = describe_data()
    commit = ds.head_commit.seq
    ds.snapshots.create("before")
    ds.add(
        sparkles.Quad(
            sparkles.NamedNode("urn:s"), sparkles.NamedNode("urn:p"), sparkles.NamedNode("urn:o")
        )
    )

    def size_at(at: int | str) -> int:
        return count(ds.query("SELECT * { ?s ?p ?o }", at=at))

    size = size_at(commit)
    with ThreadPoolExecutor(1) as pool, ds.transaction() as tx:

        def reads(_: object) -> str:
            for at in (commit, "snapshot:before"):
                assert pool.submit(size_at, at).result(timeout=30) == size
            return COPY

        assert count(tx.query(Q, describe=reads)) == 1


def test_a_refused_describe_answer_aborts_its_transaction() -> None:
    ds = describe_data()
    size = len(ds)
    quad = sparkles.Quad(
        sparkles.NamedNode("http://example.org/new"),
        sparkles.NamedNode("http://example.org/p"),
        sparkles.Literal("1"),
    )
    tx = ds.transaction()
    tx.add(quad)
    with pytest.raises(sparkles.SparklesError, match="deterministic CONSTRUCT"):
        tx.query(Q, describe=lambda _: "SELECT * { ?s ?p ?o }")
    with pytest.raises(sparkles.SparklesError):
        tx.commit()
    assert len(ds) == size


@pytest.mark.skipif(not hasattr(signal, "SIGUSR1"), reason="needs a user signal")
def test_a_handled_signal_does_not_repeat_a_describe_callable() -> None:
    ds = describe_data()
    calls: list[object] = []
    handled: list[int] = []

    def signals(resource: object) -> str:
        calls.append(resource)
        os.kill(os.getpid(), signal.SIGUSR1)
        # long enough for the main thread to run the signal's handler
        time.sleep(0.3)
        return COPY

    previous = signal.signal(signal.SIGUSR1, lambda number, _: handled.append(number))
    try:
        assert count(ds.construct(Q, describe=signals)) == 1
        assert len(calls) == 1
        assert count(ds.prepare(Q).construct(describe=signals)) == 1
        assert len(calls) == 2
    finally:
        signal.signal(signal.SIGUSR1, previous)
    assert len(handled) == 2


def test_cancellation_and_ctrl_c_reach_a_describe_callable() -> None:
    ds = describe_data()
    token = sparkles.CancelToken()

    def cancels(_: object) -> str:
        token.cancel()
        return COPY

    with pytest.raises(sparkles.CancelledError):
        ds.construct(Q, describe=cancels, cancel=token)

    def slow(_: object) -> str:
        time.sleep(0.3)
        return COPY

    with pytest.raises(sparkles.QueryTimeoutError):
        ds.construct(Q, describe=slow, timeout=0.1)

    def interrupts(_: object) -> str:
        signal.raise_signal(signal.SIGINT)
        return COPY

    with pytest.raises(KeyboardInterrupt):
        ds.construct(Q, describe=interrupts)
    assert count(ds.construct(Q)) == 3


def test_stored_describe_handlers(tmp_path: Path) -> None:
    ds = Dataset(tmp_path / "db")
    ds.load("<http://example.org/a> <http://example.org/knows> 1 .", "ttl")
    ds.queries.put("copy", COPY, parameters={"resource": {"type": "term"}})
    # one query asks for the handler, and then the dataset does
    asked: list[dict[str, Any]] = [{"describe": "query:copy"}, {}]
    for options in asked:
        assert "urn:copy" in str(list(ds.construct(Q, **options)))
        with ds.transaction() as tx:
            assert "urn:copy" in str(list(tx.query(Q, **options)))
        ds.settings.describe.set("query:copy")


def test_describe_options_in_transactions(tmp_path: Path) -> None:
    ds = Dataset(tmp_path / "db")
    ds.load(
        "<http://example.org/a> <http://example.org/p> 1 . "
        "<http://example.org/z> <http://example.org/p> <http://example.org/a> .",
        "ttl",
    )
    with ds.transaction() as tx:
        assert count(tx.query(Q)) == 1
        assert count(tx.query(Q, describe="scbd")) == 2

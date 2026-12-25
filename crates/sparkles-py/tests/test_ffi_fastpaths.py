"""The binding's conversion fast paths: solutions read from engine ids with a shared term
cache, the variable index, the shared `DefaultGraph`, rdflib type classification, borrowed
quads in `Dataset.extend`, the request thread's reply channel, and transaction writes
interleaved with reads."""

from __future__ import annotations

import gc
import sys
import threading
import time
import weakref

import pytest
from conftest import EX, ex, optional_dependency
from sparkles import (
    BlankNode,
    CancelledError,
    CancelToken,
    Dataset,
    DefaultGraph,
    InvalidInputError,
    Literal,
    NamedNode,
    Quad,
    QueryTimeoutError,
    Triple,
    Variable,
)


def wide_dataset(rows: int, graph: NamedNode | DefaultGraph | None = None) -> Dataset:
    d = Dataset()
    d.extend(
        Quad(ex(f"s{i}"), ex("p"), Literal(i % 3), graph or DefaultGraph())
        for i in range(rows)
    )
    return d


# ------------------------------------------------------------------- solutions ----


def test_solution_repeated_access_and_shared_terms() -> None:
    d = wide_dataset(3000)
    sols = list(d.query("SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o }"))
    assert len(sols) == 3000
    for sol in sols:
        first = sol["o"]
        # repeated access returns an equal term, from the result's cache
        assert sol["o"] == first
        assert sol["o"] is first
        assert sol[1] == first
        assert sol[Variable("o")] == first
        assert sol["?o"] == first
        assert sol.get("$o") == first
    # one object per distinct term across rows and batches of the same result
    objects = {id(s["o"]) for s in sols[:1500]}
    assert len({s["o"] for s in sols[:1500]}) == 3
    assert len(objects) == 3
    values = sorted(int(s["o"].value) for s in sols)
    assert values == sorted(i % 3 for i in range(3000))


def test_solution_missing_and_unbound() -> None:
    d = Dataset()
    d.load(
        '<http://ex.org/a> <http://ex.org/p> "x" .\n<http://ex.org/b> <http://ex.org/q> "y" .',
        "ntriples",
    )
    sols = list(
        d.query(
            "SELECT ?s ?o ?v WHERE { ?s ?any ?x OPTIONAL { ?s <http://ex.org/p> ?o } }"
            " ORDER BY ?s"
        )
    )
    assert [s["s"] for s in sols] == [ex("a"), ex("b")]
    a, b = sols
    assert a["o"] == Literal("x")
    assert b["o"] is None
    assert b["v"] is None
    assert "o" in a and "o" not in b and "v" not in a
    assert b.get("o", "dflt") == "dflt"
    assert a.get("nope", 1) == 1
    with pytest.raises(KeyError):
        a["nope"]
    with pytest.raises(IndexError):
        a[3]
    assert a[-3] == ex("a")
    with pytest.raises(TypeError):
        a[1.5]
    assert len(a) == 3
    assert list(b) == [ex("b"), None, None]
    assert a.as_dict() == {"s": ex("a"), "o": Literal("x")}
    assert b.as_dict() == {"s": ex("b")}
    assert a.keys() == ["s", "o", "v"]
    assert repr(b) == "<QuerySolution s=NamedNode('http://ex.org/b')>"


def test_solution_many_variables_use_index() -> None:
    d = Dataset()
    names = [f"v{i}" for i in range(12)]
    binds = " ".join(f"BIND({i} AS ?{n})" for i, n in enumerate(names))
    (sol,) = d.query(f"SELECT {' '.join('?' + n for n in names)} WHERE {{ {binds} }}")
    for i, n in enumerate(names):
        assert sol[n] == Literal(i)
        assert sol[i] == Literal(i)
        assert n in sol
    assert "v12" not in sol
    with pytest.raises(KeyError):
        sol["v12"]
    assert list(sol) == [Literal(i) for i in range(12)]


def test_solutions_outlive_iteration_and_other_results() -> None:
    d = wide_dataset(2500)
    it = d.query("SELECT ?s ?o WHERE { ?s ?p ?o } ORDER BY ?s")
    first = next(it)
    rest = list(it)
    other = list(d.query("SELECT ?o WHERE { ?s ?p ?o } LIMIT 5"))
    del it
    assert first["s"] == ex("s0")
    assert len(rest) == 2499
    assert all(s["o"] in {Literal(0), Literal(1), Literal(2)} for s in rest + other)


def test_solutions_zero_width_and_empty() -> None:
    d = Dataset()
    sols = list(d.query("SELECT * WHERE { }"))
    assert len(sols) == 1
    assert len(sols[0]) == 0
    assert list(sols[0]) == []
    assert list(d.query("SELECT ?s WHERE { ?s ?p ?o }")) == []


def test_solutions_threads_share_cache() -> None:
    d = wide_dataset(4000)
    sols = d.query("SELECT ?s ?o WHERE { ?s ?p ?o }")
    seen: list[tuple[NamedNode, Literal]] = []
    lock = threading.Lock()

    def work() -> None:
        for s in sols:
            pair = (s["s"], s["o"])
            with lock:
                seen.append(pair)

    threads = [threading.Thread(target=work) for _ in range(4)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert len(seen) == 4000
    assert len({s for s, _ in seen}) == 4000


def large_literals(rows: int, size: int) -> Dataset:
    d = Dataset()
    d.extend(
        Quad(ex(f"s{i:05}"), ex("p"), Literal(f"{i:05}" + "x" * size))
        for i in range(rows)
    )
    return d


def first_and_last_predicate(d: Dataset) -> tuple[NamedNode, NamedNode]:
    """The predicate of the first and of the last row, with every object read between."""
    rows = list(d.query("SELECT ?p ?o WHERE { ?s ?p ?o } ORDER BY ?s"))
    first = rows[0]["p"]
    for row in rows:
        row["o"]
    return first, rows[-1]["p"]


def test_solution_cache_is_bounded_by_bytes() -> None:
    # 40 objects of 60 KB stay under the cache's 8 MiB, and the predicate stays cached
    first, last = first_and_last_predicate(large_literals(40, 60_000))
    assert last is first
    # 160 such objects pass it, and the cache is cleared on the way
    first, last = first_and_last_predicate(large_literals(160, 60_000))
    assert last == first
    assert last is not first


def test_solution_cache_skips_large_terms() -> None:
    d = Dataset()
    large = Literal("y" * 100_000)
    small = Literal("small")
    for s in ("a", "b"):
        d.add(Quad(ex(s), ex("p"), large))
        d.add(Quad(ex(s), ex("q"), small))
    a, b = d.query(
        "SELECT ?large ?small WHERE { ?s <http://ex.org/p> ?large ; <http://ex.org/q> ?small }"
        " ORDER BY ?s"
    )
    # a term over 64 KiB is never cached, and each row has an object of its own
    assert a["large"] == b["large"] == large
    assert a["large"] is not b["large"]
    assert a["large"] is a["large"]
    assert a["small"] is b["small"]


def test_solution_large_cells_convert_on_first_read() -> None:
    d = Dataset()
    large = Literal("z" * 200_000)
    for i in range(1500):
        d.add(Quad(ex(f"s{i:04}"), ex("p"), large))
    it = d.query("SELECT ?s ?o WHERE { ?s <http://ex.org/p> ?o } ORDER BY ?s")
    # Each live instance of a class holds a reference to its type, so the type's count
    # of references counts the Literal objects alive.
    gc.collect()
    literals = sys.getrefcount(Literal)
    # only the subjects are read while iterating, and every row is kept
    rows = [sol for sol in it if sol["s"] is not None]
    del it
    gc.collect()
    assert len(rows) == 1500
    # no unread large cell has become a Literal
    assert sys.getrefcount(Literal) - literals < 10
    # a large cell read after the iterator is gone still converts, once per row
    first = rows[0]["o"]
    assert sys.getrefcount(Literal) - literals < 11
    assert first == large
    assert rows[0]["o"] is first
    assert rows[0].get("o") is first
    assert rows[-1]["o"] == large
    assert rows[-1]["o"] is not first
    assert "o" in rows[1]
    assert rows[1].as_dict()["o"] == large
    assert tuple(rows[2])[1] == large
    # reading every row's cell makes one Literal a row, which the count sees
    assert all(row["o"] == large for row in rows)
    assert sys.getrefcount(Literal) - literals >= 1500


def test_wide_repeated_page_fits_a_small_budget() -> None:
    d = Dataset()
    for i in range(1024):
        d.add(Quad(ex(f"s{i}"), ex("p"), Literal("same")))
    binds = " ".join(f"BIND(?o AS ?v{i})" for i in range(100))
    names = " ".join(f"?v{i}" for i in range(100))
    q = f"SELECT {names} WHERE {{ ?s <http://ex.org/p> ?o {binds} }}"
    # a page of 102,400 cells repeating one term reserves room for its ids and a small
    # table of distinct ids, not for a distinct id in every cell
    rows = list(d.query(q, max_memory_bytes=3 << 20))
    assert len(rows) == 1024
    assert rows[0]["v0"] is rows[-1]["v99"]


def test_kept_solutions_keep_only_their_own_terms() -> None:
    d = wide_dataset(5000)
    it = d.query("SELECT ?s ?o WHERE { ?s ?p ?o } ORDER BY ?s")
    # the first solution of each batch is kept and every other one is dropped
    kept = [sol for i, sol in enumerate(it) if i % 1024 == 0]
    assert len(kept) == 5
    o = kept[0]["o"]
    assert kept[0]["o"] is o
    held = sys.getrefcount(o)
    del it
    gc.collect()
    # the iterator's cache was the only other owner of the object, and went with it
    assert sys.getrefcount(o) == held - 1
    # the kept solutions still hold their own objects
    assert kept[0]["o"] is o
    names = sorted(f"s{i}" for i in range(5000))[::1024]
    assert [sol["s"] for sol in kept] == [ex(n) for n in names]
    assert [sol["o"] for sol in kept] == [Literal(int(n[1:]) % 3) for n in names]


def test_select_controls_are_checked_before_a_page_is_read() -> None:
    d = wide_dataset(3000)
    token = CancelToken()
    it = d.query("SELECT ?s ?o WHERE { ?s ?p ?o }", cancel=token)
    first = next(it)
    token.cancel()
    # the rest of the decoded page is handed out, and the next page refuses
    rest = [next(it) for _ in range(1023)]
    assert first["s"] is not None
    assert all(sol["o"] is not None for sol in rest)
    with pytest.raises(CancelledError):
        next(it)
    it = d.query("SELECT ?s ?o WHERE { ?s ?p ?o }", timeout=0.5)
    rest = [next(it) for _ in range(1024)]
    time.sleep(0.6)
    with pytest.raises(QueryTimeoutError):
        next(it)


def test_cursor_solutions_index() -> None:
    d = wide_dataset(10)
    names = [f"v{i}" for i in range(6)]
    binds = " ".join(f"BIND({i} AS ?{n})" for i, n in enumerate(names))
    with d.select_cursor(
        f"SELECT ?s {' '.join('?' + n for n in names)} WHERE {{ ?s ?p ?o {binds} }}"
    ) as cur:
        rows = list(cur)
    assert len(rows) == 10
    for row in rows:
        assert row["v5"] == Literal(5)
        assert row[Variable("v0")] == Literal(0)
        with pytest.raises(KeyError):
            row["missing"]


# ---------------------------------------------------------------- default graph ----


def test_default_graph_shared() -> None:
    d = wide_dataset(10)
    d.add(Quad(ex("n"), ex("p"), ex("o"), ex("g")))
    graphs = [q.graph_name for q in d.quads_for_pattern(graph_name=DefaultGraph())]
    assert len(graphs) == 10
    assert all(g == DefaultGraph() for g in graphs)
    assert all(g is graphs[0] for g in graphs)
    assert str(graphs[0]) == "DEFAULT"
    # a fresh one is still equal
    assert DefaultGraph() == graphs[0]
    assert Quad(ex("a"), ex("p"), ex("o")).graph_name == DefaultGraph()


# ------------------------------------------------------------------ rdflib terms ----


def test_rdflib_term_conversion() -> None:
    rdflib = optional_dependency("rdflib")

    class MyURIRef(rdflib.URIRef):
        pass

    class MyStr(str):
        pass

    d = Dataset()
    for _ in range(3):
        # the cached type lookups give the same answers as the first
        q = Quad(
            rdflib.URIRef(EX + "s"),
            rdflib.URIRef(EX + "p"),
            rdflib.Literal("v", lang="en"),
            rdflib.URIRef(EX + "g"),
        )
        assert q == Quad(ex("s"), ex("p"), Literal("v", language="en"), ex("g"))
        assert Quad(rdflib.BNode("b"), ex("p"), rdflib.Literal(3)).subject == BlankNode(
            "b"
        )
        assert Quad(MyURIRef(EX + "s"), ex("p"), ex("o")).subject == ex("s")
        d.add(Quad(ex("s"), ex("p"), ex("o"), rdflib.URIRef(EX + "g")))
        assert list(d.quads_for_pattern(rdflib.URIRef(EX + "s"), graph_name=EX + "g"))
        # a str subclass that is not an rdflib term is a str IRI
        assert list(d.quads_for_pattern(graph_name=MyStr(EX + "g")))
        # a plain str is an IRI where one is allowed, and not a predicate
        assert list(d.quads_for_pattern(graph_name=EX + "g"))
        with pytest.raises(TypeError):
            Quad(ex("s"), EX + "p", ex("o"))  # type: ignore[arg-type]
        # an rdflib Variable is not an IRI or term
        with pytest.raises(TypeError):
            Quad(rdflib.Variable("x"), ex("p"), ex("o"))  # type: ignore[arg-type]
        with pytest.raises(TypeError):
            Quad(ex("s"), ex("p"), object())  # type: ignore[arg-type]


def test_rdflib_kind_follows_class_changes() -> None:
    class Fake(str):
        pass

    # a str subclass is not a subject until its class takes an rdflib term's name
    with pytest.raises(TypeError):
        Quad(Fake(EX + "s"), ex("p"), ex("o"))  # type: ignore[arg-type]
    Fake.__module__ = "rdflib.term"
    Fake.__name__ = "URIRef"
    assert Quad(Fake(EX + "s"), ex("p"), ex("o")).subject == ex("s")  # type: ignore[arg-type]
    Fake.__name__ = "Fake"
    with pytest.raises(TypeError):
        Quad(Fake(EX + "s"), ex("p"), ex("o"))  # type: ignore[arg-type]

    # a change of bases is seen too
    uriref = type("URIRef", (str,), {"__module__": "rdflib.term"})

    class Plain(str):
        pass

    class Sub(Plain):
        pass

    with pytest.raises(TypeError):
        Quad(Sub(EX + "s"), ex("p"), ex("o"))  # type: ignore[arg-type]
    Sub.__bases__ = (uriref,)
    assert Quad(Sub(EX + "s"), ex("p"), ex("o")).subject == ex("s")  # type: ignore[arg-type]
    Sub.__bases__ = (Plain,)
    with pytest.raises(TypeError):
        Quad(Sub(EX + "s"), ex("p"), ex("o"))  # type: ignore[arg-type]


def test_rdflib_kind_keeps_no_class_alive() -> None:
    refs = []
    for i in range(100):
        temp = type(f"Temp{i}", (str,), {"payload": bytearray(1 << 16)})
        refs.append(weakref.ref(temp))
        with pytest.raises(TypeError):
            Quad(temp(EX + "s"), ex("p"), ex("o"))  # type: ignore[arg-type]
        del temp
    gc.collect()
    assert all(r() is None for r in refs)


# ----------------------------------------------------------------------- extend ----


def test_dataset_extend_borrowed_and_converted() -> None:
    d = Dataset()
    quads = [Quad(ex(f"s{i}"), ex("p"), Literal(i), ex("g")) for i in range(5000)]
    triples = [Triple(ex(f"t{i}"), ex("p"), Literal(i)) for i in range(5000)]
    assert d.extend(quads) == 5000
    assert d.extend(iter(triples)) == 5000
    assert d.extend(quads[:10] + triples[:10]) == 0
    assert len(d) == 10000
    assert Quad(ex("t7"), ex("p"), Literal(7)) in d
    # with controls, the other write path
    assert d.extend([Quad(ex("x"), ex("p"), ex("o"))], timeout=60.0) == 1
    with pytest.raises(TypeError):
        d.extend([Quad(ex("y"), ex("p"), ex("o")), "not a quad"])
    assert Quad(ex("y"), ex("p"), ex("o")) not in d


def test_dataset_extend_timeout_releases_items() -> None:
    d = Dataset()
    quads = [Quad(ex(f"w{i}"), ex("p"), Literal(i)) for i in range(200)]
    before = [sys.getrefcount(q) for q in quads]
    started = threading.Event()
    release = threading.Event()

    def hold() -> None:
        with d.transaction() as tx:
            tx.add(Quad(ex("held"), ex("p"), ex("o")))
            started.set()
            release.wait(60)

    t = threading.Thread(target=hold)
    t.start()
    try:
        assert started.wait(60)
        # the write waits for the other thread's transaction and times out on the
        # request's thread, and the borrowed quads are still released
        with pytest.raises(QueryTimeoutError):
            d.extend(quads, timeout=0.3)
    finally:
        release.set()
        t.join()
    assert [sys.getrefcount(q) for q in quads] == before
    assert d.extend(quads, timeout=60.0) == 200


def test_construct_triples_moved_out() -> None:
    d = wide_dataset(20)
    got = list(d.query("CONSTRUCT { ?s <http://ex.org/q> ?o } WHERE { ?s ?p ?o }"))
    assert len(got) == 20
    assert all(t.predicate == ex("q") for t in got)


# ------------------------------------------------------------------ transactions ----


def test_transaction_writes_interleaved_with_reads() -> None:
    d = Dataset()
    tx = d.transaction()
    qs = [Quad(ex(f"s{i}"), ex("p"), Literal(i)) for i in range(100)]
    for i, q in enumerate(qs):
        assert tx.add(q) is True
        if i % 10 == 0:
            assert q in tx
            assert len(tx.quads_for_pattern(None, ex("p"))) == i + 1
            assert tx.query("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }").__next__()[
                "n"
            ] == Literal(i + 1)
    assert tx.add(qs[0]) is False
    assert tx.remove(qs[0]) is True
    assert tx.remove(qs[0]) is False
    assert qs[0] not in tx
    stats = tx.update("INSERT DATA { <http://ex.org/u> <http://ex.org/p> 1 }")
    assert stats.inserted == 1
    assert tx.add(Quad(ex("u"), ex("p"), Literal(1))) is False
    tx.commit()
    assert len(d) == 100
    assert qs[0] not in d


def test_transaction_rollback_discards_writes() -> None:
    d = Dataset()
    with pytest.raises(RuntimeError), d.transaction() as tx:
        for i in range(50):
            tx.add(Quad(ex(f"s{i}"), ex("p"), Literal(i)))
        raise RuntimeError("boom")
    assert len(d) == 0
    tx = d.transaction()
    tx.add(Quad(ex("a"), ex("p"), ex("b")))
    tx.rollback()
    assert len(d) == 0
    with pytest.raises(InvalidInputError):
        tx.add(Quad(ex("a"), ex("p"), ex("b")))
    with d.transaction() as tx:
        tx.add(Quad(ex("a"), ex("p"), ex("b")))
    assert len(d) == 1


def test_main_thread_and_worker_thread_queries() -> None:
    d = wide_dataset(30)
    results: list[int] = []

    def work() -> None:
        for _ in range(20):
            results.append(len(list(d.query("SELECT ?s WHERE { ?s ?p ?o }"))))

    t = threading.Thread(target=work)
    t.start()
    for _ in range(20):
        assert len(list(d.query("SELECT ?s WHERE { ?s ?p ?o }"))) == 30
        assert d.ask("ASK { ?s ?p ?o }")
    t.join()
    assert results == [30] * 20


def test_lexical_getters_and_common_datatypes_reuse_python_objects() -> None:
    for term in (NamedNode("urn:example:non-ascii-ü"), Literal("hello 🌐")):
        assert term.value is term.value
    assert Literal("one").datatype is Literal("two").datatype
    assert Literal(1).datatype is Literal(2).datatype
    assert Literal(1).datatype != Literal("one").datatype


def test_arrow_stream_owns_remaining_rows() -> None:
    pa = pytest.importorskip("pyarrow")
    ds = wide_dataset(2050)
    result = ds.select("SELECT ?s ?o ?missing WHERE { ?s <http://ex.org/p> ?o }")
    next(result)
    reader = pa.RecordBatchReader.from_stream(result.arrow("ntriples"))
    assert list(result) == []
    first = reader.read_next_batch()
    assert first.num_rows + reader.read_all().num_rows == 2049
    reader.close()
    assert first.column(0)[0].as_py().startswith("<http://ex.org/s")
    assert first.column(2).null_count == first.num_rows


def test_arrow_empty_projection_preserves_bag_size() -> None:
    pa = pytest.importorskip("pyarrow")
    source = Dataset().select("SELECT * WHERE { {} UNION {} }")
    table = pa.RecordBatchReader.from_stream(source).read_all()
    assert table.num_columns == 0
    assert table.num_rows == 2


def test_solution_eviction_across_two_precomputed_pages() -> None:
    # Both pages fit separately. Page two crosses 8 MiB partway through.
    ds = large_literals(2048, 5000)
    rows = list(ds.select("SELECT ?p ?o WHERE { ?s ?p ?o } ORDER BY ?s"))
    assert len(rows) == 2048
    assert rows[1024]["p"] is rows[0]["p"]
    assert rows[-1]["p"] == rows[1024]["p"]
    assert rows[-1]["p"] is not rows[1024]["p"]


def test_arrow_repeated_terms_are_charged_until_final_buffer_release() -> None:
    pa = pytest.importorskip("pyarrow")
    ds = Dataset()
    # One decoded id, 64 expanded strings. Escaping doubles the payload.
    literal = Literal("\n" * (64 << 10))
    ds.extend(Quad(ex(f"s{i}"), ex("p"), literal) for i in range(64))
    query = "SELECT ?o WHERE { ?s ?p ?o }"

    def stream(mib: int):
        return pa.RecordBatchReader.from_stream(
            ds.select(query, max_memory_bytes=mib << 20).arrow("ntriples")
        )

    # The source and decoded term fit easily. The expanded frame cannot.
    with stream(2) as reader, pytest.raises(pa.ArrowException, match="BudgetExceededError"):
        reader.read_next_batch()

    # A data buffer alone must keep its detached reservation alive.
    with stream(6) as reader:
        first = reader.read_next_batch()
        assert first.num_rows == 31
        data = first.column(0).buffers()[2]
        del first
        with pytest.raises(pa.ArrowException, match="BudgetExceededError"):
            reader.read_next_batch()
    assert data.slice(0, 3).to_pybytes() == b'"\\n'
    del data

    # With the previous frame released each pull fits the very same limit.
    with stream(6) as reader:
        assert reader.read_next_batch().num_rows == 31
        assert reader.read_next_batch().num_rows == 31
        assert reader.read_next_batch().num_rows == 2


def test_arrow_oversized_row_survives_early_stream_disposal() -> None:
    pa = pytest.importorskip("pyarrow")
    ds = Dataset()
    literal = Literal("x" * (256 << 10))
    ds.extend(Quad(ex(f"s{i}"), ex("p"), literal) for i in range(3))
    # One row alone exceeds the frame target, despite sharing a single term.
    binds = " ".join(f"BIND(?o AS ?v{i})" for i in range(17))
    names = " ".join(f"?v{i}" for i in range(17))
    query = f"SELECT {names} WHERE {{ ?s ?p ?o {binds} }}"
    limited = ds.select(query, max_memory_bytes=3 << 20).arrow("ntriples")
    with pa.RecordBatchReader.from_stream(limited) as reader:
        with pytest.raises(pa.ArrowException, match="BudgetExceededError"):
            reader.read_next_batch()
    reader = pa.RecordBatchReader.from_stream(ds.select(query).arrow("ntriples"))
    batch = reader.read_next_batch()
    assert batch.num_rows == 1
    reader.close()
    del reader, ds
    gc.collect()
    assert batch.column(16)[0].as_py() == str(literal)


def test_arrow_checks_cancellation_inside_an_already_decoded_page() -> None:
    pa = pytest.importorskip("pyarrow")
    token = CancelToken()
    rows = wide_dataset(10).select("SELECT ?s WHERE { ?s ?p ?o }", cancel=token)
    next(rows)
    with pa.RecordBatchReader.from_stream(rows) as reader:
        token.cancel()
        with pytest.raises(pa.ArrowException, match="CancelledError"):
            reader.read_next_batch()

"""Tests for reusable PreparedQuery (sync + async) and expanded sparkles.aio parity."""

from __future__ import annotations

import asyncio
import threading
from contextlib import closing
from pathlib import Path

import pytest
import sparkles
from sparkles import (
    CancelToken,
    Dataset,
    InvalidInputError,
    Literal,
    NamedNode,
    Quad,
    SparqlSyntaxError,
    Triple,
    Variable,
    aio,
)


async def assert_no_owned_threads() -> None:
    assert not [
        t.name for t in threading.enumerate() if t.name.startswith("sparkles-aio-")
    ]


@pytest.mark.parametrize("method", ["select_cursor", "graph_cursor"])
def test_prepared_cursor_validates_lists_before_form(method: str) -> None:
    with Dataset() as ds:
        text = "ASK { ?s <urn:p> ?o }"
        direct = getattr(ds, method)
        prepared = getattr(ds.prepare(text), method)
        invalid = {"s": [sparkles.BlankNode("b")]}
        with pytest.raises(InvalidInputError, match="list parameter") as error:
            direct(text, bindings=invalid)
        with pytest.raises(InvalidInputError) as actual:
            prepared(invalid)
        assert str(actual.value) == str(error.value)
        with pytest.raises(InvalidInputError, match="batch rows and bytes"):
            prepared(invalid, batch_rows=0)
        valid = {"s": [NamedNode("urn:s")]}
        with pytest.raises(sparkles.UnsupportedError) as wrong_form:
            direct(text, bindings=valid)
        with pytest.raises(sparkles.UnsupportedError) as prepared_form:
            prepared(valid)
        assert str(prepared_form.value) == str(wrong_form.value)


def test_wide_prepared_bindings_and_cancellation() -> None:
    with Dataset() as ds:
        names = [f"p{i}" for i in range(1024)]
        query = ds.prepare("SELECT " + " ".join("?" + n for n in names) + " WHERE {}")
        bindings = {name: Literal(i) for i, name in enumerate(names)}
        assert len(query.parameters) == len(names)
        with pytest.raises(InvalidInputError, match="unknown_param"):
            query.select({**bindings, "unknown_param": Literal(0)})
        token = CancelToken()
        token.cancel()
        with pytest.raises(sparkles.CancelledError):
            query.select_cursor(bindings, cancel=token)
        with query.select_cursor(bindings) as cursor:
            row = next(cursor)
            assert row[names[-1]] == bindings[names[-1]]


def test_sync_prepared_query_all_forms_and_validation() -> None:
    ds = Dataset()
    ex = lambda local: NamedNode(f"http://ex.org/{local}")
    ds.extend(
        [
            Quad(ex("alice"), ex("name"), Literal("Alice")),
            Quad(ex("bob"), ex("name"), Literal("Bob")),
            Quad(ex("alice"), ex("knows"), ex("bob")),
        ]
    )

    sel = ds.prepare(
        "SELECT ?name WHERE { ?person <http://ex.org/name> ?name }"
    )
    assert sel.kind == "select"
    assert sel.variables == [Variable("name")]
    assert Variable("person") in sel.parameters
    assert Variable("name") in sel.parameters

    r1 = list(sel.select({"person": ex("alice")}))
    assert [row["name"].value for row in r1] == ["Alice"]

    # Variable keys and list bindings both work
    r2 = list(sel.select({Variable("person"): [ex("alice"), ex("bob")]}))
    assert sorted(row["name"].value for row in r2) == ["Alice", "Bob"]

    # Unknown binding variable is rejected with InvalidInputError
    with pytest.raises(InvalidInputError):
        sel.select({"unknown_var": ex("alice")})

    # Invalid syntax fails at prepare() time
    with pytest.raises(SparqlSyntaxError):
        ds.prepare("SELECT ?x WHERE { BROKEN")

    # SELECT * preserves variable order
    star = ds.prepare("SELECT * WHERE { ?s <http://ex.org/name> ?name }")
    assert star.variables == [Variable("s"), Variable("name")]
    star_rows = list(star.select({"s": ex("bob")}))
    assert len(star_rows) == 1
    assert star_rows[0]["name"].value == "Bob"

    # Streaming cursors work on prepared queries
    with sel.select_cursor({"person": ex("alice")}) as cur:
        assert cur.stats()["timing"]["parseMs"] == 0
        rows = list(cur)
    assert [r["name"].value for r in rows] == ["Alice"]

    with sel.cursor({"person": ex("bob")}) as cur:
        rows = list(cur)
    assert [r["name"].value for r in rows] == ["Bob"]

    # ASK prepared query
    ask_q = ds.prepare("ASK { ?s <http://ex.org/knows> ?o }")
    assert ask_q.kind == "ask"
    assert ask_q.ask({"s": ex("alice"), "o": ex("bob")}) is True
    assert ask_q.ask({"s": ex("bob"), "o": ex("alice")}) is False
    with pytest.raises(InvalidInputError):
        ask_q.cursor({"s": ex("alice")})

    # CONSTRUCT prepared query with template-bound variable
    con_q = ds.prepare(
        "CONSTRUCT { ?s <http://ex.org/label> ?name } WHERE { ?s <http://ex.org/name> ?name }"
    )
    assert con_q.kind == "construct"
    triples = list(con_q.construct({"s": ex("alice")}))
    assert len(triples) == 1
    assert triples[0] == Triple(ex("alice"), ex("label"), Literal("Alice"))

    with con_q.graph_cursor({"s": ex("bob")}) as gcur:
        quads = list(gcur)
    assert len(quads) == 1
    assert quads[0].object == Literal("Bob")

    # Prepared prefixes apply on every execution
    pref_q = ds.prepare(
        "SELECT ?name WHERE { ?s ex:name ?name }",
        prefixes={"ex": "http://ex.org/"},
    )
    assert [r["name"].value for r in pref_q.select({"s": ex("alice")})] == ["Alice"]

    # Point-in-time read (`at=`) and visibility of new commits
    ds.snapshots.create("before_carol")
    ds.add(Quad(ex("carol"), ex("name"), Literal("Carol")))
    assert [r["name"].value for r in sel.select({"person": ex("carol")})] == ["Carol"]
    assert list(sel.select({"person": ex("carol")}, at="snapshot:before_carol")) == []

    with pref_q.select_cursor(
        {"s": [ex("bob"), ex("bob"), ex("carol")]},
        at="snapshot:before_carol",
        batch_rows=1,
    ) as cur:
        assert [r["name"].value for r in cur] == ["Bob", "Bob"]
    with pref_q.select_cursor({"s": ex("carol")}) as cur:
        assert cur.stats()["timing"]["parseMs"] == 0
        assert [r["name"].value for r in cur] == ["Carol"]

    # Rejects execution after owning dataset closes
    ds.close()
    with pytest.raises(InvalidInputError):
        sel.select({"person": ex("alice")})


def test_async_prepared_query_and_cursors() -> None:
    async def run() -> None:
        ex = lambda local: NamedNode(f"http://ex.org/{local}")
        async with aio.Dataset() as ds:
            await ds.extend(
                [
                    Quad(ex("alice"), ex("name"), Literal("Alice")),
                    Quad(ex("bob"), ex("name"), Literal("Bob")),
                ]
            )
            pq = await ds.prepare(
                "SELECT ?name WHERE { ?s ex:name ?name }",
                prefixes={"ex": "http://ex.org/"},
            )
            assert pq.kind == "select"
            assert pq.variables == [Variable("name")]
            rows = list(await pq.select({"s": ex("alice")}))
            assert [r["name"].value for r in rows] == ["Alice"]

            async with (await pq.cursor({"s": ex("bob")})) as cur:
                assert (await cur.stats())["timing"]["parseMs"] == 0
                seen = [r["name"].value async for r in cur]
            assert seen == ["Bob"]

            with pytest.raises(InvalidInputError):
                await pq.select({"missing": ex("alice")})

            con = await ds.prepare(
                "CONSTRUCT { ?s <http://ex.org/label> ?name } WHERE { ?s <http://ex.org/name> ?name }"
            )
            triples = list(await con.construct({"s": ex("alice")}))
            assert len(triples) == 1
            assert triples[0].object == Literal("Alice")

            async with (await con.cursor({"s": ex("bob")})) as gcur:
                quads = [q async for q in gcur]
            assert len(quads) == 1
            assert quads[0].object == Literal("Bob")

            ask_q = await ds.prepare("ASK { ?s <http://ex.org/name> ?name }")
            assert await ask_q.ask({"s": ex("alice")}) is True
            with pytest.raises(InvalidInputError):
                await ask_q.cursor()

            # Pre-cancelled token refuses dispatch
            tok = CancelToken()
            tok.cancel()
            with pytest.raises(sparkles.CancelledError):
                await pq.select({"s": ex("alice")}, cancel=tok)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_async_bulk_load_export_quads_and_transaction_parity(tmp_path: Path) -> None:
    async def run() -> None:
        ex = lambda local: NamedNode(f"http://ex.org/{local}")
        loop_thread = threading.get_ident()
        progress_events: list[tuple[float, str, int]] = []

        def on_progress(fraction: float, message: str) -> None:
            progress_events.append((fraction, message, threading.get_ident()))

        f1 = tmp_path / "a.nt"
        f2 = tmp_path / "b.nt"
        f1.write_text('<http://ex.org/a> <http://ex.org/p> "1" .\n', encoding="utf-8")
        f2.write_text('<http://ex.org/b> <http://ex.org/p> "2" .\n', encoding="utf-8")

        async with aio.Dataset(tmp_path / "db") as ds:
            n_files = await ds.load_files([f1, f2], progress=on_progress)
            assert n_files == 2
            # Give loop callbacks a turn to flush
            await asyncio.sleep(0)
            assert progress_events
            for frac, _msg, tid in progress_events:
                assert 0.0 <= frac <= 1.0
                assert tid == loop_thread

            # Throwing progress callback must not break load
            def bad_progress(_f: float, _m: str) -> None:
                raise RuntimeError("boom")

            n_str = await ds.load(
                '<http://ex.org/c> <http://ex.org/p> "3" .',
                "ntriples",
                progress=bad_progress,
            )
            assert n_str == 1
            assert await ds.count() == 3

            # Dump to bytes and to file
            dumped = await ds.dump(format="ntriples")
            assert dumped is not None and b"http://ex.org/c" in dumped
            out_file = tmp_path / "out.nt"
            assert await ds.dump(out_file, "ntriples") is None
            assert out_file.exists() and "http://ex.org/a" in out_file.read_text("utf-8")

            # Quad CRUD, prefixes, named_graphs, contains_all, replace, apply_patch
            g = ex("g1")
            q1 = Quad(ex("x"), ex("p"), Literal("v1"), g)
            q2 = Quad(ex("y"), ex("p"), Literal("v2"), g)
            assert await ds.add(q1) is True
            assert await ds.contains(q1) is True
            assert await ds.extend([q2]) == 1
            assert await ds.contains_all([q1, q2]) == [True, True]
            assert g in await ds.named_graphs()
            found = await ds.quads_for_pattern(predicate=ex("p"), graph_name=g)
            assert len(found) == 2
            assert await ds.remove(q1) is True
            assert await ds.clear_graph(g) == 1

            await ds.set_prefix("ex", "http://ex.org/")
            assert (await ds.prefixes()).get("ex") == "http://ex.org/"
            assert await ds.remove_prefix("ex") is True

            patch = await ds.apply_patch(
                'TX .\nA <http://ex.org/d> <http://ex.org/p> "4" .\nTC .\n'
            )
            assert patch.inserted == 1

            rep = await ds.replace(
                '<http://ex.org/only> <http://ex.org/p> "sole" .',
                format="ntriples",
            )
            assert rep == 1
            assert await ds.count() == 1

            # Expanded aio.Transaction methods
            async with ds.transaction() as tx:
                tq = Quad(ex("txs"), ex("p"), Literal("txv"))
                assert await tx.add(tq) is True
                assert await tx.contains(tq) is True
                assert len(await tx.quads_for_pattern(subject=ex("txs"))) == 1
                assert await tx.ask("ASK { <http://ex.org/txs> <http://ex.org/p> ?o }")
                rows = list(await tx.select("SELECT ?o { <http://ex.org/txs> <http://ex.org/p> ?o }"))
                assert [r["o"].value for r in rows] == ["txv"]
                triples = list(
                    await tx.construct(
                        "CONSTRUCT { ?s <http://ex.org/out> ?o } WHERE { ?s <http://ex.org/p> ?o }"
                    )
                )
                assert len(triples) >= 1
            assert await ds.contains(Quad(ex("txs"), ex("p"), Literal("txv"))) is True

            await ds.clear()
            assert await ds.count() == 0
        await assert_no_owned_threads()

    asyncio.run(run())


def test_async_admin_handles_and_maintenance(tmp_path: Path) -> None:
    async def run() -> None:
        ex = lambda local: NamedNode(f"http://ex.org/{local}")
        async with aio.Dataset(tmp_path / "admin_db") as ds:
            await ds.load(
                """
                @prefix ex: <http://ex.org/> .
                @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                ex:Dog rdfs:subClassOf ex:Animal .
                ex:fido a ex:Dog ; ex:label "good dog" .
                """,
                "turtle",
            )
            head = await ds.head_commit()
            assert head.seq >= 1

            # Snapshots & History
            snap = await ds.snapshots.create("s1", note="initial")
            assert snap.name == "s1"
            assert (await ds.snapshots.get("s1")) is not None
            assert any(s.name == "s1" for s in await ds.snapshots.list())

            commits = await ds.history.commits(limit=10)
            assert len(commits) >= 1
            assert (await ds.history.status()) is not None

            await ds.add(Quad(ex("rex"), ex("label"), Literal("hound")))
            diff = await ds.history.diff("snapshot:s1")
            assert diff.added == 1
            changes = await ds.history.changes(0)
            assert changes.head.seq >= head.seq
            assert await ds.snapshots.delete("s1") is True

            # Stats, explain, compact, backup, clone_to, clear_cache
            st = await ds.stats()
            assert st["quads"] >= 4
            plan = await ds.explain("SELECT ?s WHERE { ?s <http://ex.org/label> ?o }")
            assert isinstance(plan, dict)
            await ds.clear_cache()

            comp_events: list[float] = []
            comp = await ds.compact(progress=lambda f, _m: comp_events.append(f))
            assert isinstance(comp, dict)

            bdir = await ds.backup(tmp_path / "backup_out")
            assert Path(bdir).exists()
            cloned = await ds.clone_to(tmp_path / "clone_out")
            assert isinstance(cloned, dict)

            # Reasoning & Validation
            rr = await ds.reasoning.run("rdfs")
            assert rr.inferred >= 1
            assert await ds.reasoning.status() is not None
            assert await ds.reasoning.clear() >= 1

            shapes = """
                @prefix sh: <http://www.w3.org/ns/shacl#> .
                @prefix ex: <http://ex.org/> .
                ex:DogShape a sh:NodeShape ;
                    sh:targetClass ex:Dog ;
                    sh:property [ sh:path ex:label ; sh:minCount 1 ] .
            """
            report = await ds.validation.shacl(shapes, format="turtle")
            assert report.conforms is True

            # Branches
            br = await ds.branches.create("feature", note="work")
            assert br["name"] == "feature"
            assert (await ds.branches.get("feature"))["name"] == "feature"
            updated = await ds.branches.update("feature", note="updated")
            assert updated["note"] == "updated"
            assert any(b["name"] == "feature" for b in await ds.branches.list())
            await ds.branches.delete("feature")

            # Settings
            desc = await ds.settings.describe.get()
            assert isinstance(desc, dict)
            await ds.settings.describe.set("outgoing")
            await ds.settings.describe.reset()

            # Stored queries
            await ds.queries.put(
                "by_label",
                "SELECT ?s WHERE { ?s <http://ex.org/label> ?label }",
                parameters={"label": {"type": "string"}},
            )
            assert any(item[0] == "by_label" for item in await ds.queries.list())
            qres = list(await ds.queries.run("by_label", {"label": "good dog"}))
            assert len(qres) == 1
            assert await ds.queries.delete("by_label") is True

            # Indexes (text index status/enable/disable)
            await ds.indexes.text.enable()
            assert (await ds.indexes.text.status()) is not None
            await ds.indexes.text.disable()
        await assert_no_owned_threads()

    asyncio.run(run())


def test_prepared_query_unicode_keywords_subquery_and_base_prefix_consistency() -> None:
    ds = Dataset()
    ex = lambda local: NamedNode(f"http://ex.org/{local}")
    ds.extend(
        [
            Quad(ex("alice"), ex("name"), Literal("Alice")),
            Quad(ex("bob"), ex("name"), Literal("Bob")),
            Quad(ex("alice"), ex("knows"), ex("bob")),
        ]
    )

    # Multi-byte Unicode variable name must not panic and must project/bind cleanly
    uni = ds.prepare("SELECT ?é WHERE { ?s <http://ex.org/name> ?é }")
    assert uni.kind == "select"
    assert uni.variables == [Variable("é")]
    assert Variable("é") in uni.parameters
    assert [r["é"].value for r in uni.select({"s": ex("alice")})] == ["Alice"]

    # Variables named ?where and ?from must not confuse projection extraction
    kw = ds.prepare(
        "SELECT ?where ?from WHERE { ?where <http://ex.org/name> ?from }"
    )
    assert kw.variables == [Variable("where"), Variable("from")]
    kw_rows = list(kw.select({"where": ex("bob")}))
    assert [(r["where"], r["from"].value) for r in kw_rows] == [(ex("bob"), "Bob")]

    # SELECT * with a subquery must expose only outer visible variables, not inner locals
    sub = ds.prepare(
        "SELECT * WHERE { { SELECT ?outer WHERE { ?inner <http://ex.org/name> ?outer } } }"
    )
    assert sub.variables == [Variable("outer")]
    assert sorted(r["outer"].value for r in sub.select()) == ["Alice", "Bob"]

    # Prepared base_iri and prefixes apply consistently in eager and cursor modes,
    # and execution-time overrides are rejected.
    rel = ds.prepare(
        "SELECT ?name WHERE { ?s <name> ?name . ?s ex:knows ?other }",
        base_iri="http://ex.org/",
        prefixes={"ex": "http://ex.org/"},
    )
    assert [r["name"].value for r in rel.select({"s": ex("alice")})] == ["Alice"]
    with rel.select_cursor({"s": ex("alice")}) as cur:
        assert [r["name"].value for r in cur] == ["Alice"]
    with pytest.raises(TypeError):
        rel.select({"s": ex("alice")}, base_iri="http://other.org/")  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        rel.select({"s": ex("alice")}, prefixes={"ex": "http://other.org/"})  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        rel.select_cursor({"s": ex("alice")}, base_iri="http://other.org/")  # type: ignore[call-arg]

    # CONSTRUCT with prepared prefixes + graph_cursor with IRI binding
    con = ds.prepare(
        "CONSTRUCT { ?s ex:label ?name } WHERE { ?s ex:name ?name }",
        prefixes={"ex": "http://ex.org/"},
    )
    assert len(list(con.construct({"s": ex("alice")}))) == 1
    with con.graph_cursor({"s": ex("alice")}) as gcur:
        assert len(list(gcur)) == 1

    # Variables appearing only in < and <= comparisons must be recognized and bindable
    xsd_int = NamedNode("http://www.w3.org/2001/XMLSchema#integer")
    ds.extend(
        [
            Quad(ex("n1"), ex("score"), Literal("10", datatype=xsd_int)),
            Quad(ex("n2"), ex("score"), Literal("20", datatype=xsd_int)),
        ]
    )
    lt_q = ds.prepare(
        "SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v < ?ceiling) }"
    )
    assert Variable("ceiling") in lt_q.parameters
    assert [
        r["s"] for r in lt_q.select({"ceiling": Literal("15", datatype=xsd_int)})
    ] == [ex("n1")]

    le_q = ds.prepare(
        "SELECT ?s WHERE { ?s <http://ex.org/score> ?v FILTER(?v <= ?ceiling) }"
    )
    assert Variable("ceiling") in le_q.parameters
    assert sorted(
        r["s"].value
        for r in le_q.select({"ceiling": Literal("20", datatype=xsd_int)})
    ) == ["http://ex.org/n1", "http://ex.org/n2"]

    # Valid IRIs containing Unicode whitespace (U+00A0) stay opaque through `>`
    nbsp_ask = ds.prepare("BASE <http://example.org/a\u00a0b/> ASK { ?s <p> ?v }")
    assert nbsp_ask.kind == "ask"
    assert nbsp_ask.ask() is False

    nbsp_sel = ds.prepare(
        "SELECT ?s WHERE { ?s <http://example.org/p\u00a0?ghost)> ?v }"
    )
    assert nbsp_sel.kind == "select"
    assert nbsp_sel.variables == [Variable("s")]
    assert Variable("ghost") not in nbsp_sel.parameters


def test_async_bulk_post_dispatch_cancel_and_timeout(tmp_path: Path) -> None:
    import time

    class CancellingStream:
        def __init__(self, tok: CancelToken) -> None:
            self._tok = tok
            self._calls = 0

        def read(self, _n: int = -1) -> bytes:
            self._calls += 1
            if self._calls == 1:
                return b'<http://ex.org/s0> <http://ex.org/p> "0" .\n'
            self._tok.cancel()
            return b'<http://ex.org/s1> <http://ex.org/p> "1" .\n'

    class SlowStream:
        def __init__(self) -> None:
            self._calls = 0

        def read(self, _n: int = -1) -> bytes:
            self._calls += 1
            if self._calls == 1:
                return b'<http://ex.org/s0> <http://ex.org/p> "0" .\n'
            time.sleep(0.25)
            return b""

    async def run() -> None:
        ex = lambda local: NamedNode(f"http://ex.org/{local}")
        async with aio.Dataset(tmp_path / "cancel_db") as ds:
            # 1. Post-dispatch cancel during aio.Dataset.load()
            tok_load = CancelToken()
            with pytest.raises(sparkles.CancelledError):
                await ds.load(
                    CancellingStream(tok_load),
                    "ntriples",
                    cancel=tok_load,
                )
            assert await ds.count() == 0

            # 2. Post-dispatch timeout during aio.Dataset.load()
            with pytest.raises(sparkles.QueryTimeoutError):
                await ds.load(SlowStream(), "ntriples", timeout=0.05)
            assert await ds.count() == 0

            # 3. Deterministic post-dispatch cancel during load_files (progress runs before store write)
            files = []
            for i in range(4):
                p = tmp_path / f"chunk_{i}.nt"
                p.write_text(
                    f'<http://ex.org/s{i}> <http://ex.org/p> "{i}" .\n',
                    encoding="utf-8",
                )
                files.append(p)
            sync_ds = Dataset(tmp_path / "sync_cancel_db")
            try:
                tok_files = CancelToken()
                sync_ds.load_files(
                    files,
                    cancel=tok_files,
                    progress=lambda _f, _m: tok_files.cancel(),
                )
                pytest.fail("expected CancelledError from sync load_files")
            except sparkles.CancelledError:
                assert len(sync_ds) == 0
            finally:
                sync_ds.close()

            # 4. CSV stream cancellation stops after the read that requests cancel,
            #    and successful async CSV load delivers progress events.
            class CancellingCsvStream:
                def __init__(self, tok: CancelToken) -> None:
                    self._tok = tok
                    self.reads = 0

                def read(self, _n: int = -1) -> bytes:
                    self.reads += 1
                    if self.reads == 1:
                        self._tok.cancel()
                        return b"id,name\n1,Alice\n"
                    raise AssertionError("CSV stream must stop after cancellation")

            tok_csv = CancelToken()
            csv_stream = CancellingCsvStream(tok_csv)
            with pytest.raises(sparkles.CancelledError):
                await ds.load(
                    csv_stream,
                    "csv",
                    base_iri="http://ex.org/table/",
                    cancel=tok_csv,
                )
            assert csv_stream.reads == 1
            assert await ds.count() == 0

            csv_progress: list[float] = []
            csv_inserted = await ds.load(
                "id,name\n1,Alice\n",
                "csv",
                base_iri="http://ex.org/table/",
                progress=lambda f, _m: csv_progress.append(f),
            )
            await asyncio.sleep(0)
            assert csv_inserted >= 1
            assert csv_progress and csv_progress[-1] == 1.0
            await ds.clear()
            assert await ds.count() == 0

            # 4b. Post-EOF CSV conversion cancellation (after reader returns EOF)
            #     cancels inside tabular converter checkpoints and commits 0 quads.
            tmpl_path = tmp_path / "post_eof.rq"
            tmpl_path.write_text(
                'CONSTRUCT { ?s <http://ex.org/name> ?name } WHERE { BIND(IRI(CONCAT("http://ex.org/", ?id)) AS ?s) }\n',
                encoding="utf-8",
            )
            big_csv = (
                "id,name\n"
                + "".join(f"{i},row{i}\n" for i in range(4000))
            ).encode("utf-8")
            tok_post_eof = CancelToken()
            eof_seen = threading.Event()

            class EofThenCancelCsvStream:
                def __init__(self) -> None:
                    self._pos = 0

                def read(self, n: int = -1) -> bytes:
                    if self._pos >= len(big_csv):
                        eof_seen.set()
                        return b""
                    end = len(big_csv) if n < 0 else min(len(big_csv), self._pos + n)
                    chunk = big_csv[self._pos : end]
                    self._pos = end
                    return chunk

            def cancel_after_eof() -> None:
                if eof_seen.wait(timeout=5.0):
                    tok_post_eof.cancel()

            canceller = threading.Thread(target=cancel_after_eof)
            canceller.start()
            try:
                with pytest.raises(sparkles.CancelledError):
                    await ds.load(
                        EofThenCancelCsvStream(),
                        "csv",
                        template=tmpl_path,
                        cancel=tok_post_eof,
                    )
            finally:
                canceller.join(timeout=5.0)
            assert eof_seen.is_set()
            assert await ds.count() == 0

            # 4c. CSV template query honours the original absolute deadline across read + template eval
            slow_tmpl_path = tmp_path / "slow_tmpl.rq"
            slow_tmpl_path.write_text(
                """
                CONSTRUCT { ?s <http://ex.org/v> ?out } WHERE {
                    VALUES ?a { 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 }
                    VALUES ?b { 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 }
                    VALUES ?c { 1 2 3 4 5 6 7 8 9 10 }
                    BIND(IRI(CONCAT("http://ex.org/", ?id)) AS ?s)
                    BIND(CONCAT(?name, "-", STR(?a), "-", STR(?b), "-", STR(?c)) AS ?out)
                }
                """,
                encoding="utf-8",
            )
            slow_csv_bytes = (
                "id,name\n" + "".join(f"{i},row{i}\n" for i in range(400))
            ).encode("utf-8")

            # Delay the EOF read until most of the budget has elapsed. Dispatch
            # and CSV parsing share that interval, even on a busy runner.
            timeout = 1.5
            read_budget = 1.0

            class DelayedCsvStream:
                def __init__(self) -> None:
                    self._sent = False
                    self.eof_at: float | None = None

                def read(self, _n: int = -1) -> bytes:
                    if self._sent:
                        if self.eof_at is None:
                            time.sleep(max(0.0, started + read_budget - time.monotonic()))
                            self.eof_at = time.monotonic()
                        return b""
                    self._sent = True
                    return slow_csv_bytes

            stream = DelayedCsvStream()
            started = time.monotonic()
            with pytest.raises(sparkles.QueryTimeoutError):
                await ds.load(
                    stream,
                    "csv",
                    template=slow_tmpl_path,
                    timeout=timeout,
                )
            finished = time.monotonic()
            # EOF must precede the deadline. Allow scheduling slack at completion
            # while still ruling out a fresh timeout starting at EOF.
            assert stream.eof_at is not None
            assert stream.eof_at < started + timeout - 0.1
            assert started + timeout <= finished < started + timeout + read_budget / 2
            assert await ds.count() == 0

            # 5. Failed aio.Transaction.extend after >64 items caught inside transaction
            #    stages ZERO partial rows while retaining prior unrelated writes.
            prior = Quad(ex("prior"), ex("p"), Literal("keep"))

            def failing_after_70():
                for i in range(70):
                    yield Quad(ex(f"fail{i}"), ex("p"), Literal(str(i)))
                raise RuntimeError("boom after 70")

            async with ds.transaction() as tx:
                await tx.add(prior)
                with pytest.raises(RuntimeError, match="boom after 70"):
                    await tx.extend(failing_after_70())
            assert await ds.count() == 1
            assert await ds.contains(prior) is True

            # Same check for cancellation after >64 items caught inside transaction
            tok_tx = CancelToken()
            prior2 = Quad(ex("prior2"), ex("p"), Literal("keep2"))

            def cancelling_after_70():
                for i in range(200):
                    if i == 70:
                        tok_tx.cancel()
                    yield Quad(ex(f"tc{i}"), ex("p"), Literal(str(i)))

            async with ds.transaction() as tx:
                await tx.add(prior2)
                with pytest.raises(sparkles.CancelledError):
                    await tx.extend(cancelling_after_70(), cancel=tok_tx)
            assert await ds.count() == 2
            assert await ds.contains(prior2) is True

            # Same check for invalid item after >64 valid items caught inside transaction
            bad_items: list[object] = [
                Quad(ex(f"inv{i}"), ex("p"), Literal(str(i))) for i in range(70)
            ]
            bad_items.append("not-a-quad")
            async with ds.transaction() as tx:
                with pytest.raises(TypeError):
                    await tx.extend(bad_items)
            assert await ds.count() == 2
            await ds.clear()

            # 6. Post-dispatch timeout during aio.Transaction.extend()
            def slow_quads():
                for i in range(200):
                    if i == 1:
                        time.sleep(0.15)
                    yield Quad(ex(f"slow{i}"), ex("p"), Literal(str(i)))

            with pytest.raises(sparkles.QueryTimeoutError):
                async with ds.transaction() as tx:
                    await tx.extend(slow_quads(), timeout=0.05)
            assert await ds.count() == 0

            # 7. Native Dataset.extend cancels while waiting on an active writer lock
            lock_ds = Dataset()
            try:
                tok_wait = CancelToken()
                entered = threading.Event()
                errors: list[BaseException] = []

                def run_blocked_extend() -> None:
                    entered.set()
                    try:
                        lock_ds.extend(
                            [Quad(ex("w0"), ex("p"), Literal("v"))],
                            cancel=tok_wait,
                        )
                    except BaseException as exc:
                        errors.append(exc)

                with lock_ds.transaction():
                    worker = threading.Thread(target=run_blocked_extend)
                    worker.start()
                    entered.wait(timeout=2.0)
                    time.sleep(0.05)
                    tok_wait.cancel()
                    worker.join(timeout=5.0)
                    assert not worker.is_alive()
                assert len(errors) == 1
                assert isinstance(errors[0], sparkles.CancelledError)
                assert len(lock_ds) == 0

                # 7b. Single absolute deadline spans BOTH iterable consumption AND writer wait
                #     Each 250ms phase fits separately, but together they exceed 400ms.
                #     Retry if scheduling delay exhausts the deadline before the iterator ends.
                exercised_both_phases = False
                for _attempt in range(3):
                    deadline_errors: list[BaseException] = []
                    iter_done = threading.Event()
                    iter_exhausted = threading.Event()

                    def deadline_quads():
                        try:
                            time.sleep(0.25)
                            yield Quad(ex("dl0"), ex("p"), Literal("v"))
                            iter_exhausted.set()
                        finally:
                            iter_done.set()

                    def run_deadline_extend() -> None:
                        try:
                            # A timeout at the first yield can leave the generator suspended.
                            with closing(deadline_quads()) as quads:
                                lock_ds.extend(quads, timeout=0.4)
                        except BaseException as exc:
                            deadline_errors.append(exc)

                    with lock_ds.transaction():
                        worker2 = threading.Thread(target=run_deadline_extend)
                        worker2.start()
                        assert iter_done.wait(timeout=2.0)
                        if iter_exhausted.is_set():
                            time.sleep(0.25)
                    worker2.join(timeout=5.0)
                    assert not worker2.is_alive()
                    assert len(deadline_errors) == 1
                    assert isinstance(deadline_errors[0], sparkles.QueryTimeoutError)
                    assert len(lock_ds) == 0
                    if iter_exhausted.is_set():
                        exercised_both_phases = True
                        break
                assert exercised_both_phases
            finally:
                lock_ds.close()

            # 8. Post-dispatch cancel during aio.Dataset.extend()
            tok_ext = CancelToken()

            def cancelling_ds_quads():
                for i in range(200):
                    if i == 5:
                        tok_ext.cancel()
                    yield Quad(ex(f"d{i}"), ex("p"), Literal(str(i)))

            with pytest.raises(sparkles.CancelledError):
                await ds.extend(cancelling_ds_quads(), cancel=tok_ext)
            assert await ds.count() == 0

            # 9. clone_to accepts Iterable[str] graphs cleanly
            await ds.add(Quad(ex("g1s"), ex("p"), Literal("v"), ex("g1")))
            cloned = await ds.clone_to(
                tmp_path / "clone_graph", graphs=["http://ex.org/g1"]
            )
            assert cloned["quads"] == 1
        await assert_no_owned_threads()

    asyncio.run(run())

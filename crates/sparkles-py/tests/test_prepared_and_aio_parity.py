"""Tests for reusable PreparedQuery (sync + async) and expanded sparkles.aio parity."""

from __future__ import annotations

import asyncio
import threading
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

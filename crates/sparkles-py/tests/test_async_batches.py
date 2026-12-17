"""Regression tests using the installed native extension and its real workers."""

import asyncio
import io
import json
import threading
import weakref

import pytest
from sparkles import (
    CancelledError,
    CancelToken,
    ConflictError,
    Dataset,
    InvalidInputError,
    Literal,
    NamedNode,
    Quad,
    QueryTimeoutError,
    aio,
    parse,
)

P = NamedNode("urn:p")


def quad(i, width=1):
    return Quad(NamedNode(f"urn:s{i}"), P, Literal("é" * width))


def test_stream_bounds_snapshot_and_input_thread():
    async def run():
        async with aio.Dataset() as ds:
            data = [quad(i, 400) for i in range(9)]
            await ds.extend(data)
            seen = []

            def probes():
                for item in data:
                    seen.append(threading.get_ident())
                    yield item

            scan = await ds.quad_cursor(predicate=P, batch_bytes=1400)
            checks = await ds.probe_cursor(probes(), batch_bytes=1400)
            assert not seen
            await ds.remove(data[-1])
            assert await anext(checks)
            assert 1 <= len(seen) <= 2
            assert not checks._pending
            assert seen[0] != threading.get_ident()
            first = await anext(scan)
            assert not scan._pending
            assert set([first] + [q async for q in scan]) == set(data)
            assert [x async for x in checks] == [True] * 8
            assert len(set(seen)) == 1
            assert await ds.contains_all(iter(data)) == [True] * 8 + [False]
            assert checks._native is scan._native is None
            async with await ds.quad_cursor(batch_bytes=1) as small:
                assert await anext(small) in data
                assert not small._pending
            assert small._native is None
            with pytest.raises(InvalidInputError):
                await ds.probe_cursor([], batch_rows=0)
            with pytest.raises(QueryTimeoutError):
                await ds.quad_cursor(timeout=0)

    asyncio.run(run())


def test_native_scan_checks_deadline_and_composed_token_before_first_match():
    with Dataset() as ds:
        ds.add(quad(0))
        caller = CancelToken()
        token = CancelToken()._with_cancel(caller)
        scan = ds._quad_batches(None, None, None, None)
        with pytest.raises(QueryTimeoutError):
            scan._next_batch(1, 1024, token, 0.0)
        scan.close()
        scan = ds._quad_batches(None, None, None, None)
        caller.cancel()
        with pytest.raises(CancelledError):
            scan._next_batch(1, 1024, token, None)
        scan.close()


def test_stream_failure_cancellation_and_retained_lifetime():
    async def run():
        ds = aio.Dataset()
        await ds.add(quad(1))

        def broken():
            yield quad(1)
            raise ValueError("probe input failed")

        checks = await ds.probe_cursor(broken())
        assert await anext(checks)
        with pytest.raises(ValueError, match="probe input failed"):
            await anext(checks)
        assert checks._native is None
        with pytest.raises(InvalidInputError):
            await anext(checks)
        token = CancelToken()
        cursor = await ds.quad_cursor(cancel=token)
        token.cancel()
        with pytest.raises(CancelledError):
            await anext(cursor)
        token = CancelToken()
        buffered = await ds.probe_cursor([quad(1)] * 4, cancel=token)
        assert await anext(buffered)
        token.cancel()
        with pytest.raises(CancelledError):
            await anext(buffered)
        assert not buffered._pending and buffered._native is None
        retained = await ds.quad_cursor()
        await ds.aclose()
        assert [item async for item in retained] == [quad(1)]
        assert ds._worker._closed

    asyncio.run(run())


def test_repeated_cancel_during_close_awaits_worker_and_releases_iterator():
    async def run():
        entered, release = threading.Event(), threading.Event()

        def blocked():
            entered.set()
            assert release.wait(5)
            yield quad(0)

        ds = aio.Dataset()
        items = blocked()
        ref = weakref.ref(items)
        stream = await ds.probe_cursor(items)
        del items
        await ds.aclose()
        reading = asyncio.create_task(anext(stream))
        assert await asyncio.to_thread(entered.wait, 5)
        closing = asyncio.create_task(stream.aclose())
        await asyncio.sleep(0)
        for _ in range(2):
            closing.cancel()
            await asyncio.sleep(0)
            assert not closing.done()
        release.set()
        with pytest.raises(asyncio.CancelledError):
            await closing
        with pytest.raises(CancelledError):
            await reading
        await stream.aclose()
        assert ds._worker._closed and stream._native is None
        assert ref() is None

    asyncio.run(run())


def test_concurrent_reads_preserve_transaction_affinity():
    async def run():
        async with aio.Dataset() as ds, aio.Dataset() as other:
            data = [quad(i) for i in range(70)]
            await asyncio.gather(ds.extend(data), other.extend(data))
            async with ds.transaction() as tx:
                await tx.add(quad(100))

                async def read(dataset):
                    async with await dataset.quad_cursor(batch_rows=3) as stream:
                        return {q async for q in stream}

                a, b, c, staged = await asyncio.wait_for(
                    asyncio.gather(
                        read(ds), read(ds), read(other), tx.contains(quad(100))
                    ),
                    timeout=5,
                )
                assert a == b == c == set(data)
                assert staged
                with pytest.raises(ConflictError, match="transaction"):
                    await ds.add(quad(101))
            assert await ds.contains(quad(100))

    asyncio.run(run())


def test_partial_serialization_is_explicit_and_keeps_pending_rows(tmp_path):
    async def run():
        async with aio.Dataset() as ds:
            await ds.extend([quad(i) for i in range(6)])
            query = "SELECT ?s WHERE { ?s ?p ?o } ORDER BY ?s"
            async with await ds.select_cursor(query, batch_rows=3) as rows:
                first = await anext(rows)
                with pytest.raises(InvalidInputError, match="partial"):
                    await rows.serialize()
                await ds.add(quad(99))
                result = json.loads(await rows.serialize(partial=True))
                bindings = result["results"]["bindings"]
                assert [r["s"]["value"] for r in bindings] == [
                    f"urn:s{i}" for i in range(1, 6)
                ]
                assert first["s"] == quad(0).subject
                assert rows.status == "complete"
                assert (await rows.stats())["emittedRows"] == 6
            query = "CONSTRUCT WHERE { ?s ?p ?o }"
            graph = await ds.graph_cursor(query, batch_rows=3)
            start = await anext(graph)
            path = tmp_path / "suffix.nq"
            await graph.serialize(path, "nquads", partial=True)
            assert set(parse(path=path)) == set(await ds.quads_for_pattern()) - {start}
            fresh = await ds.select_cursor("SELECT * { ?s ?p ?o }")
            sink = io.BytesIO()
            await fresh.serialize(sink, "tsv")
            assert len(sink.getvalue().splitlines()) == 8
            assert fresh.status == "complete"
            with pytest.raises(InvalidInputError):
                await fresh.serialize(partial=True)

    asyncio.run(run())


def test_administration_matches_native(tmp_path):
    async def run():
        with Dataset(tmp_path / "native") as native:
            async with aio.Dataset(tmp_path / "async") as ds:
                native.add(quad(0))
                await ds.add(quad(0))
                query = "SELECT * WHERE { ?s ?p ?o }"
                assert (await ds.explain(query))["summary"] == native.explain(query)[
                    "summary"
                ]
                async with await ds.select_cursor(query) as cursor:
                    with native.select_cursor(query) as other:
                        assert await cursor.plan() == other.plan()
                report = await ds.schema.report(limit=1)
                expected = native.schema.report(limit=1)
                for key in ("totals", "classes", "predicates", "selection"):
                    assert report[key] == expected[key]
                for attr, args, kwargs in [
                    ("describe", ("outgoing",), {}),
                    ("aggregate_errors", ("spec",), {}),
                    ("compaction", ({"enabled": False},), {}),
                    ("quota", (), {"max_bytes": 1 << 26}),
                    ("retention", (), {"keep_commits": 4}),
                    ("change_log", ({"keepCommits": 5},), {}),
                ]:
                    sync = getattr(native.settings, attr)
                    handle = getattr(ds.settings, attr)
                    expected = sync.set(*args, **kwargs)
                    result = await handle.set(*args, **kwargs)
                    assert type(result) is type(expected)
                    actual, expected = await handle.get(), sync.get()
                    if attr == "quota":
                        assert actual["maxBytes"] == expected["maxBytes"]
                    else:
                        assert actual == expected
                    assert type(await handle.reset()) is type(sync.reset())

    asyncio.run(run())


def test_decoded_cursor_batches_charge_text_and_preserve_partial_suffix():
    async def run():
        async with aio.Dataset() as ds:
            await ds.extend(quad(i, 5000) for i in range(8))
            prepared = await ds.prepare("SELECT ?o { ?s ?p ?o }")
            rows = await prepared.select_cursor(batch_bytes=1024)
            first = await anext(rows)
            assert first["o"] == quad(0, 5000).object and not rows._pending
            assert (
                len(
                    json.loads(await rows.serialize(partial=True))["results"][
                        "bindings"
                    ]
                )
                == 7
            )
            graph = await ds.graph_cursor(
                "CONSTRUCT WHERE { ?s ?p ?o }", batch_bytes=1024
            )
            await anext(graph)
            assert not graph._pending
            assert len([q async for q in graph]) == 7

    asyncio.run(run())

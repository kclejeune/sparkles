"""Snapshot parity and the first-release format boundary through installed bindings."""

import asyncio
import json
import tarfile
import threading
from pathlib import Path

import pytest
import sparkles
from sparkles import Dataset, aio

REQUEST = {"algorithm": "wcc", "projection": "edges"}
EDGE = "<urn:a> <urn:p> <urn:b> ."
MORE = "INSERT DATA { <urn:b> <urn:p> <urn:c> }"
PRIVATE = "INSERT DATA { <urn:c> <urn:p> <urn:d> }"


def test_algorithm_snapshot_and_rollback():
    with Dataset() as ds:
        ds.load(EDGE, "nt")
        ds.algorithms.projections.put("edges", {"predicates": ["urn:p"]})
        ds.snapshots.create("base")
        at = ds.head_commit.seq
        ds.update(MORE)
        assert ds.algorithms.stats(REQUEST, at=at)["nodes"] == 2
        with ds.transaction() as tx:
            tx.update(PRIVATE)
            assert tx.algorithm_stats(REQUEST)["nodes"] == 4
            assert ds.algorithms.stats(REQUEST)["nodes"] == 3
            with pytest.raises(sparkles.BudgetExceededError):
                tx.algorithm_stats(REQUEST, max_memory_bytes=1)
            tx.rollback()
        assert ds.algorithms.stats(REQUEST)["nodes"] == 3
        with pytest.raises(sparkles.InvalidInputError):
            tx.algorithm_stats(REQUEST)


def test_async_snapshot_and_independent_clone(tmp_path):
    async def run():
        async with aio.Dataset(tmp_path / "store") as ds:
            await ds.load(EDGE, "nt")
            await ds.algorithms.projections.put("edges", {"predicates": ["urn:p"]})
            await ds.snapshots.create("base")
            await ds.queries.put("extend", MORE, kind="update", owner="alice")
            assert await ds.queries.get("extend") is None
            assert (await ds.queries.update("extend", owner="alice"))["inserted"] == 1
            assert await ds.queries.delete("extend", owner="alice")
            old = await ds.algorithms.stats(REQUEST, at="snapshot:base")
            assert old["nodes"] == 2
            assert len(list(await ds.algorithms.run(REQUEST))) == 3
            async with ds.transaction() as tx:
                await tx.update(PRIVATE)
                assert (await tx.algorithm_stats(REQUEST))["nodes"] == 4
            assert (await ds.algorithms.stats(REQUEST))["nodes"] == 4
            token = sparkles.CancelToken()
            token.cancel()
            with pytest.raises(sparkles.CancelledError):
                await ds.algorithms.stats(REQUEST, cancel=token)
            clone = await ds.clone_to_memory(at="snapshot:base")
        async with clone:
            assert await clone.count() == 1
            await clone.update(MORE)
            assert await clone.count() == 2

    asyncio.run(run())


def archived_books(tmp_path, label="35e7cae4"):
    archive = Path(__file__).resolve().parents[3] / "testsuite" / "formats" / label / "fixture.tar.gz"
    with tarfile.open(archive) as fixture:
        fixture.extractall(tmp_path, filter="data")
    return tmp_path / "data" / "databases" / "books"


@pytest.mark.parametrize("case", ["index4", "headerless", "future-reader", "future-format"])
def test_async_open_rejects_incompatible_files_without_repair(tmp_path, case):
    path = archived_books(tmp_path)
    generation = path / "gen-0003"
    if case == "headerless":
        file = generation / "wal.log"
        # The archived WAL uses fixed 33-byte records. Remove only its header.
        file.write_bytes(file.read_bytes()[33:])
    else:
        file = generation / "meta.json" if case == "index4" else path / "dataset.json"
        value = json.loads(file.read_text())
        if case == "index4":
            value["format_version"] = 4
        else:
            value["minimumReader" if case == "future-reader" else "format"] = 65535
        file.write_text(json.dumps(value))
    original = file.read_bytes()

    async def run():
        with pytest.raises(sparkles.SparklesError):
            async with aio.Dataset(path):
                pytest.fail("an incompatible dataset must fail at open")

    asyncio.run(run())
    assert file.read_bytes() == original


@pytest.mark.parametrize("label", ["35e7cae4", "8dd019da", "c7a6811c"])
def test_x16_async_bulk_and_admin(tmp_path, label):
    path = archived_books(tmp_path, label)

    async def run():
        if label != "35e7cae4":
            original = (path / "dataset.json").read_bytes()
            with pytest.raises(sparkles.SparklesError, match=r"sparkles dump.*sparkles load"):
                async with aio.Dataset(path) as ds:
                    await ds.load(EDGE, "nt")
            assert (path / "dataset.json").read_bytes() == original
            return

        loop_thread = threading.get_ident()

        def sources():
            assert threading.get_ident() != loop_thread
            for index in range(2):
                source = tmp_path / f"{index}.nt"
                source.write_text(f"<urn:s{index}> <urn:p> <urn:o> .\n")
                yield source

        async with aio.Dataset(path) as ds:
            assert (await ds.head_commit()).seq == 5
            assert await ds.load_files(sources()) == 2
            assert (await ds.head_commit()).seq == 6
            await ds.snapshots.create("before-patch")
            patch = "TX .\nA " + EDGE + "\nTC .\n"
            with pytest.raises(sparkles.QueryTimeoutError):
                await ds.apply_patch(patch, timeout=0)
            assert (await ds.head_commit()).seq == 6
            assert (await ds.apply_patch(patch)).inserted == 1
            await ds.compact()
            await ds.branches.create("checked")
            await ds.clone_to(tmp_path / "copy")
        assert json.loads((tmp_path / "copy" / "dataset.json").read_text())["format"] == 2
        async with aio.Dataset(tmp_path / "copy") as copy:
            assert await copy.ask("ASK {" + EDGE + "}")
        async with aio.Dataset(path) as reopened:
            assert await reopened.ask("ASK {" + EDGE + "}")
            assert not await reopened.ask("ASK {" + EDGE + "}", at="snapshot:before-patch")

    asyncio.run(run())


@pytest.mark.skipif("backup" not in sparkles.FEATURES, reason="built without backup")
def test_async_backup_round_trip(tmp_path):
    repo = sparkles.BackupRepository.open((tmp_path / "repo").as_uri())

    async def run():
        with pytest.raises(KeyError):
            await aio.Dataset.from_catalog(catalog, "unknown")
        async with await aio.Dataset.from_catalog(catalog, "source") as ds:
            await ds.load(EDGE, "nt")
            backups = ds.backups(repo)
            assert (await backups.create("first")).name == "first"
            assert (await backups.list())[0].name == "first"
            await backups.verify("first")
            await backups.restore_to_dir("first", tmp_path / "restored")
        async with aio.Dataset(tmp_path / "restored") as ds:
            assert await ds.count() == 1

    with sparkles.Catalog(tmp_path / "catalog") as catalog:
        source = catalog.create("source")
        asyncio.run(run())
        assert len(source) == 1


def test_algorithm_history_conflicts_with_owned_transaction():
    with Dataset() as ds:
        ds.load(EDGE, "nt")
        ds.algorithms.projections.put("edges", {"predicates": ["urn:p"]})
        at = ds.head_commit.seq
        ds.update(MORE)
        with ds.transaction():
            with pytest.raises(sparkles.ConflictError):
                ds.algorithms.stats(REQUEST, at=at, timeout=1)
            assert ds.algorithms.stats(REQUEST)["nodes"] == 3


def test_async_algorithm_history_conflicts_with_owned_transaction():
    async def run():
        async with aio.Dataset() as ds:
            await ds.load(EDGE, "nt")
            await ds.algorithms.projections.put("edges", {"predicates": ["urn:p"]})
            await ds.snapshots.create("base")
            await ds.update(MORE)
            async with ds.transaction():
                with pytest.raises(sparkles.ConflictError):
                    await ds.algorithms.stats(REQUEST, at="snapshot:base", timeout=1)
                assert (await ds.algorithms.stats(REQUEST))["nodes"] == 3

    asyncio.run(run())


def test_algorithm_stats_budget_includes_cold_history(tmp_path):
    # The projection fits into 64 KiB. Replaying the unrelated predicate does not.
    request = {"algorithm": "wcc", "projection": {"predicates": ["urn:p"]}}
    with Dataset(tmp_path) as ds:
        ds.load(EDGE + "\n" + "".join(f"<urn:s{i}> <urn:q> <urn:b> .\n" for i in range(5000)), "nt")
        at = ds.head_commit.seq
        ds.snapshots.create("base")
        ds.update(MORE)
    with Dataset(tmp_path) as ds:
        with pytest.raises(sparkles.BudgetExceededError):
            ds.algorithms.stats(request, at=at, max_memory_bytes=65536)
        assert ds.algorithms.stats(request, at=at)["nodes"] == 2


WRITE = {
    "algorithm": "pageRank",
    "projection": {"predicates": ["urn:p"]},
    "write": {"graph": "urn:out", "predicates": {"score": "urn:rank"}},
}


def test_algorithm_write_late_cancel_preserves_commit():
    with Dataset() as ds:
        ds.load(EDGE, "nt")
        token = sparkles.CancelToken()

        def cancel_on_commit(fraction, message):
            if fraction == 1.0:
                token.cancel()

        report = ds.algorithms.run_write(WRITE, cancel=token, progress=cancel_on_commit)
        assert token.cancelled and report["status"] == "complete" and report["commits"] == 1
        assert ds.ask("ASK { GRAPH <urn:out> { ?s <urn:rank> ?v } }")


def test_async_algorithm_write_caller_cancel_during_admission(tmp_path):
    async def run():
        async with await aio.Dataset.from_catalog(catalog, "source") as ds:
            token = sparkles.CancelToken()
            computing = asyncio.Event()
            with source.transaction() as tx:
                task = asyncio.create_task(ds.algorithms.run_write(
                    WRITE, cancel=token, timeout=3, progress=lambda *_: computing.set()
                ))
                await asyncio.wait_for(computing.wait(), 2)
                # Keep the competing writer until the algorithm has stopped.
                await asyncio.sleep(0.05)
                assert not task.done()
                token.cancel()
                with pytest.raises(sparkles.CancelledError):
                    await asyncio.wait_for(task, 2)
                tx.rollback()
            assert not await ds.ask("ASK { GRAPH <urn:out> { ?s <urn:rank> ?v } }")

    with sparkles.Catalog(tmp_path / "catalog") as catalog:
        source = catalog.create("source")
        source.load(EDGE, "nt")
        asyncio.run(run())


@pytest.mark.parametrize("memory", [True, False])
@pytest.mark.parametrize("stop", ["cancel", "deadline", "last"])
def test_async_clone_controls_graph_enumeration(tmp_path, memory, stop):
    import time

    async def run():
        async with aio.Dataset() as ds:
            token = sparkles.CancelToken()

            def graphs():
                if stop == "deadline":
                    time.sleep(0.1)
                elif stop == "cancel":
                    token.cancel()
                yield "urn:g"
                if stop != "last":
                    pytest.fail("clone kept enumerating after cancellation or timeout")
                token.cancel()

            destination = tmp_path / "clone"
            call = ds.clone_to_memory if memory else ds.clone_to
            args = () if memory else (destination,)
            expected = sparkles.QueryTimeoutError if stop == "deadline" else sparkles.CancelledError
            with pytest.raises(expected):
                await call(*args, graphs=graphs(), cancel=token, timeout=0.05 if stop == "deadline" else 2)
            assert not destination.exists()

    asyncio.run(run())


def test_async_history_wait_observes_caller_cancellation(tmp_path):
    async def run():
        async with await aio.Dataset.from_catalog(catalog, "source") as ds:
            token = sparkles.CancelToken()
            # The synchronous owner holds the writer on a different thread
            # from the async dataset's worker, so this read may wait.
            with source.transaction():
                task = asyncio.create_task(ds.algorithms.stats(
                    REQUEST, at="snapshot:base", cancel=token, timeout=3
                ))
                await asyncio.sleep(0.05)
                assert not task.done()
                token.cancel()
                with pytest.raises(sparkles.CancelledError):
                    await asyncio.wait_for(task, 2)
            assert (await ds.algorithms.stats(REQUEST, at="snapshot:base"))["nodes"] == 2

    with sparkles.Catalog(tmp_path / "catalog") as catalog:
        source = catalog.create("source")
        source.load(EDGE, "nt")
        source.algorithms.projections.put("edges", {"predicates": ["urn:p"]})
        source.snapshots.create("base")
        source.update(MORE)
        asyncio.run(run())

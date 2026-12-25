"""Async parity tests for the Dataset handles exposed on sparkles.aio."""

from __future__ import annotations

import asyncio
import json
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
from sparkles import (
    FEATURES,
    CancelToken,
    CancelledError,
    ConflictError,
    Dataset,
    NotFoundError,
    QueryTimeoutError,
    aio,
)

PACK = Path(__file__).resolve().parents[3] / "testsuite/memory/demo21-core.json"


async def assert_no_owned_threads() -> None:
    assert not [
        t.name for t in threading.enumerate() if t.name.startswith("sparkles-aio-")
    ]


def test_aio_exports_all_dataset_handles() -> None:
    expected = {
        "AgentMemory",
        "Evidence",
        "Forms",
        "Gate",
        "GraphOverview",
        "GraphQL",
        "GraphQLConfig",
        "Jobs",
        "Ontologies",
        "Views",
    }
    assert expected.issubset(set(aio.__all__))
    for name in expected:
        assert hasattr(aio, name), name


def test_aio_graph_overview_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.update(
                """
                PREFIX ex: <http://ex.org/>
                INSERT DATA {
                  ex:a a ex:Person ; ex:livesIn ex:p1 .
                  ex:b a ex:Person ; ex:livesIn ex:p2 .
                  ex:p1 a ex:Place .
                  ex:p2 a ex:Place .
                }
                """
            )
            groups = await ds.graph.groups({"class": "http://ex.org/Person"}, limit=3)
            assert isinstance(groups, dict)
            facets = await ds.graph.facets(
                {"class": "http://ex.org/Person"}, candidates=True
            )
            assert isinstance(facets, dict)
            cancelled = CancelToken()
            cancelled.cancel()
            with pytest.raises(CancelledError):
                await ds.graph.groups({"class": "http://ex.org/Person"}, cancel=cancelled)
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("shacl" not in FEATURES, reason="requires shacl feature")
def test_aio_forms_handle() -> None:
    async def run() -> None:
        settings = {"shapes": "graphs", "graphs": ["urn:shapes"]}
        async with aio.Dataset() as ds:
            await ds.update(
                """
                PREFIX ex: <http://ex.org/>
                INSERT DATA {
                  ex:alice a ex:Person ; ex:name "Alice Lima" .
                }
                """
            )
            await ds.load(
                """
                @prefix sh: <http://www.w3.org/ns/shacl#> .
                @prefix ex: <http://ex.org/> .
                @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
                ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
                  sh:property [ sh:path ex:name ; sh:name "Name" ; sh:minCount 1 ; sh:datatype xsd:string ] .
                """,
                "turtle",
                to_graph="urn:shapes",
            )
            model = await ds.forms.model("http://ex.org/alice", settings=settings)
            assert model["formFormat"] == 1
            change = {
                "focus": "http://ex.org/alice",
                "changes": [
                    {
                        "field": "<http://ex.org/name>",
                        "remove": [{"type": "literal", "value": "Alice Lima"}],
                        "add": [{"type": "literal", "value": "Alice Smith"}],
                    }
                ],
                "expect": {"<http://ex.org/name>": [{"type": "literal", "value": "Alice Lima"}]},
            }
            checked = await ds.forms.check(change, settings=settings)
            assert isinstance(checked, dict)
            saved = await ds.forms.save(change, settings=settings)
            assert isinstance(saved, dict)
            assert await ds.ask(
                'ASK { <http://ex.org/alice> <http://ex.org/name> "Alice Smith" }'
            )
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_agent_memory_handle() -> None:
    pack = json.loads(PACK.read_text())

    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.update(pack["setup"])
            assert (await ds.agent_memory.link_entities(pack["link"]))["mentions"][0][
                "verdict"
            ] == "exact"
            draft = (await ds.agent_memory.shape_template(pack["template"]))["assertion"]
            draft["idempotencyKey"] = pack["key"]
            preview = await ds.agent_memory.assert_facts(draft)
            assert not preview["committed"]
            recalled = await ds.agent_memory.recall(pack["recall"])
            assert isinstance(recalled, dict)
            timeline = await ds.agent_memory.entity_timeline(
                {"entity": draft["facts"][0]["s"]}
            )
            assert timeline["entries"] == []
            cancelled = CancelToken()
            cancelled.cancel()
            with pytest.raises(CancelledError):
                await ds.agent_memory.recall(pack["recall"], cancel=cancelled)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_evidence_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            settings = await ds.evidence.settings()
            assert isinstance(settings, dict)
            holds = await ds.evidence.holds()
            assert isinstance(holds, dict)
            head = await ds.head_commit()
            hold_id = str(uuid.uuid4())
            acquired = await ds.evidence.acquire_hold(
                [{"commit": head.seq}], id=hold_id
            )
            assert acquired["created"] is True
            released = await ds.evidence.release_hold(hold_id)
            assert released is True
            assert await ds.evidence.release_hold(hold_id) is False
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("ontology" not in FEATURES, reason="requires ontology feature")
def test_aio_ontology_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            edited = await ds.ontology.edit(
                add=[
                    "Declaration(Class(<http://ex.org/Animal>))",
                    "Declaration(Class(<http://ex.org/Dog>))",
                    "SubClassOf(<http://ex.org/Dog> <http://ex.org/Animal>)",
                ]
            )
            assert isinstance(edited, dict)
            summary = await ds.ontology.summary()
            assert isinstance(summary, dict)
            axioms = await ds.ontology.axioms()
            assert isinstance(axioms, dict)
            entities = await ds.ontology.entities()
            assert isinstance(entities, dict)
            hierarchy = await ds.ontology.hierarchy()
            assert isinstance(hierarchy, dict)
            classified = await ds.ontology.classify()
            assert isinstance(classified, dict)
            checked = await ds.ontology.check()
            assert isinstance(checked, dict)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_jobs_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            settings = await ds.jobs.settings()
            assert isinstance(settings, dict)
            listed = await ds.jobs.list()
            assert isinstance(listed, dict)
            assert await ds.jobs.get("00000000-0000-0000-0000-000000000000") is None
            recurring = await ds.jobs.recurring()
            assert isinstance(recurring, list)
            deliveries = await ds.jobs.deliveries()
            assert isinstance(deliveries, list)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_job_worker_operations() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.jobs.configure(
                {
                    "format": 1,
                    "profile": 1,
                    "enabled": True,
                    "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}},
                }
            )
            assert await ds.jobs.claim() is None
            await ds.jobs.submit("collect", {"page": 1}, "one")
            lease = await ds.jobs.claim(["collect"])
            renewed = await ds.jobs.renew(lease["run"], lease["token"], extend_ms=5000)
            assert renewed["version"] == lease["version"] + 1
            receipt = await ds.jobs.publish(
                lease["run"],
                lease["token"],
                str(uuid.uuid4()),
                insert=["<urn:s> <urn:p> <urn:o> <urn:g> ."],
                expected_version=renewed["version"],
            )
            assert receipt["inserted"] == 1
            await ds.jobs.submit("collect", {"page": 2}, "two")
            lease = await ds.jobs.claim()
            failed = await ds.jobs.fail(lease["run"], lease["token"], "bad input")
            assert failed["state"] == "failed"
            with pytest.raises(ConflictError) as lost:
                await ds.jobs.renew(lease["run"], lease["token"])
            assert lost.value.code == "lease-lost"
            assert (await ds.jobs.resume())["recovery"] is None
            with pytest.raises(NotFoundError):
                await ds.jobs.resolve_delivery(str(uuid.uuid4()), discard=True)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_gate_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            suites = await ds.gate.get("main")
            assert isinstance(suites, list)
            runs = await ds.gate.runs("main")
            assert isinstance(runs, dict)
            updated = await ds.gate.set("main", [])
            assert updated == []
        await assert_no_owned_threads()

    asyncio.run(run())


def test_aio_views_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
            explained = await ds.views.explain("SELECT ?s WHERE { ?s <urn:p> <urn:o> }")
            assert isinstance(explained, dict)
            created = await ds.views.put(
                "items", "SELECT ?s WHERE { ?s <urn:p> <urn:o> }", wait=10.0
            )
            assert isinstance(created, dict)
            assert await ds.views.get("items") is not None
            names = [item["name"] for item in await ds.views.list()]
            assert "items" in names
            built = await ds.views.wait_built("items", 10.0)
            assert isinstance(built, dict)
            rows = await ds.views.read("items")
            assert isinstance(rows, dict)
            assert len(rows["rows"]) == 1
            await ds.views.rebuild("items")
            assert await ds.views.delete("items") is True
            definition = {
                "query": "CONSTRUCT { ?s a <urn:C> } WHERE { ?s <urn:p> ?o }",
                "mode": "graph",
            }
            await ds.views.put("typed", definition=definition, wait=10.0)
            graph = "urn:x-sparkles:view:typed"
            assert await ds.views.graphs() == [
                {"graph": graph, "view": "typed", "undeclassified": True}
            ]
            assert await ds.views.delete("typed", drop_graph=True) is True
            assert await ds.views.declassify_graph(graph) is True
            assert await ds.views.graphs() == []
            assert await ds.views.get("items") is None
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("graphql" not in FEATURES, reason="requires graphql feature")
def test_aio_graphql_handle() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            assert isinstance(ds.graphql.config, aio.GraphQLConfig)
            assert await ds.graphql.versions() == []
            assert await ds.graphql.sdl() is None
            assert await ds.graphql.config.get() is None
            assert await ds.graphql.config.reset() is False
            await ds.update(
                "PREFIX ex: <http://ex.org/> INSERT DATA { ex:a a ex:Item ; ex:name 'A' }"
            )
            drafted = await ds.graphql.draft(timeout=None)
            assert isinstance(drafted, dict)
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("ontology" not in FEATURES, reason="requires ontology feature")
def test_aio_ontology_write_classification_and_commit_preservation() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            seen_writes: list[bool] = []
            orig = aio.Ontologies._controlled

            async def spy(self, fn, *, cancel=None, progress=None, timeout=None, write=False):
                seen_writes.append(write)
                return await orig(
                    self, fn, cancel=cancel, progress=progress, timeout=timeout, write=write
                )

            handle = ds.ontology
            handle._controlled = spy.__get__(handle, aio.Ontologies)  # type: ignore[method-assign]
            await handle.summary(imports=True)
            assert seen_writes[-1] is False
            await handle.summary(imports="fetch")
            assert seen_writes[-1] is True
            await handle.classify(target=None, imports=True)
            assert seen_writes[-1] is False
            await handle.classify(target="urn:inferred", imports=True)
            assert seen_writes[-1] is True
            await handle.edit(add=["Declaration(Class(<http://ex.org/Widget>))"])
            assert seen_writes[-1] is True
            await handle.remove_entity("http://ex.org/Widget")
            assert seen_writes[-1] is True
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("shacl" not in FEATURES, reason="requires shacl feature")
def test_forms_save_respects_combined_caller_cancellation(tmp_path: Path) -> None:
    settings = {"shapes": "graphs", "graphs": ["urn:shapes"]}
    change = {
        "focus": "http://ex.org/alice",
        "changes": [
            {
                "field": "<http://ex.org/name>",
                "remove": [{"type": "literal", "value": "Alice Lima"}],
                "add": [{"type": "literal", "value": "Alice Cancelled"}],
            }
        ],
        "expect": {"<http://ex.org/name>": [{"type": "literal", "value": "Alice Lima"}]},
    }
    with Dataset(tmp_path / "forms-cancel-db") as ds:
        ds.update(
            'PREFIX ex: <http://ex.org/> INSERT DATA { ex:alice a ex:Person ; ex:name "Alice Lima" . }'
        )
        ds.load(
            """
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix ex: <http://ex.org/> .
            @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
            ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
              sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:datatype xsd:string ] .
            """,
            "turtle",
            to_graph="urn:shapes",
        )
        holder_ready = threading.Event()
        release_holder = threading.Event()

        def hold_writer() -> None:
            with ds.transaction() as tx:
                holder_ready.set()
                release_holder.wait(5)
                tx.rollback()

        with ThreadPoolExecutor(max_workers=2) as pool:
            holder = pool.submit(hold_writer)
            assert holder_ready.wait(5)
            owned = CancelToken()
            caller = CancelToken()
            combined = owned._with_cancel(caller)
            saving = pool.submit(
                lambda: ds.forms.save(change, settings=settings, cancel=combined)
            )
            time.sleep(0.05)
            caller.cancel()
            with pytest.raises(CancelledError):
                saving.result(timeout=5)
            release_holder.set()
            holder.result(timeout=5)
        assert not owned.cancelled
        assert not ds.ask(
            'ASK { <http://ex.org/alice> <http://ex.org/name> "Alice Cancelled" }'
        )


def test_gate_merge_respects_combined_cancellation_and_deadline() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            topic = await ds.branches.create("topic")
            main_info = next(b for b in await ds.branches.list() if b["name"] == "main")
            request = {
                "source": "topic",
                "target": "main",
                "expectSource": 0,
                "expectTarget": 0,
                "expectSourceId": topic["id"],
                "expectTargetId": main_info["id"],
                "checks": ["suite"],
                "reason": "override",
            }
            caller = CancelToken()
            caller.cancel()
            with pytest.raises(CancelledError):
                await ds.gate.merge(request, cancel=caller)
            owned = CancelToken()
            combined = owned._with_cancel(caller)
            native = await ds._ensure_open()
            with pytest.raises(CancelledError):
                native.gate.merge(request, cancel=combined)

            holder_ready = threading.Event()
            release_holder = threading.Event()

            def hold_writer() -> None:
                with native.transaction() as tx:
                    holder_ready.set()
                    release_holder.wait(5)
                    tx.rollback()

            with ThreadPoolExecutor(max_workers=2) as pool:
                holder = pool.submit(hold_writer)
                assert holder_ready.wait(5)
                with pytest.raises(QueryTimeoutError):
                    native.gate.merge(request, timeout=0.05)
                live_caller = CancelToken()
                live_combined = CancelToken()._with_cancel(live_caller)
                merging = pool.submit(
                    lambda: native.gate.merge(request, cancel=live_combined)
                )
                time.sleep(0.05)
                live_caller.cancel()
                with pytest.raises(CancelledError):
                    merging.result(timeout=5)
                release_holder.set()
                holder.result(timeout=5)
        await assert_no_owned_threads()

    asyncio.run(run())


def test_jobs_publish_stops_before_its_commit() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.jobs.configure(
                {
                    "format": 1,
                    "profile": 1,
                    "enabled": True,
                    "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}},
                }
            )
            await ds.jobs.submit("collect", {}, "one")
            lease = await ds.jobs.claim()
            operation = str(uuid.uuid4())
            arguments = (lease["run"], lease["token"], operation)
            insert = ["<urn:s> <urn:p> <urn:o> <urn:g> ."]
            native = await ds._ensure_open()
            holder_ready = threading.Event()
            release_holder = threading.Event()

            def hold_writer() -> None:
                with native.transaction() as tx:
                    holder_ready.set()
                    release_holder.wait(5)
                    tx.rollback()

            with ThreadPoolExecutor(max_workers=2) as pool:
                holder = pool.submit(hold_writer)
                assert holder_ready.wait(5)
                with pytest.raises(QueryTimeoutError):
                    native.jobs.publish(*arguments, insert=insert, timeout=0.05)
                caller = CancelToken()
                publishing = asyncio.create_task(
                    ds.jobs.publish(*arguments, insert=insert, cancel=caller)
                )
                await asyncio.sleep(0.05)
                caller.cancel()
                with pytest.raises(CancelledError):
                    await asyncio.wait_for(publishing, 5)
                release_holder.set()
                holder.result(timeout=5)
            assert (await ds.jobs.get(lease["run"]))["state"] == "leased"
            receipt = await ds.jobs.publish(*arguments, insert=insert)
            assert not receipt["replayed"]
        await assert_no_owned_threads()

    asyncio.run(run())


def test_gate_set_respects_combined_cancellation() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            native = await ds._ensure_open()
            holder_ready = threading.Event()
            release_holder = threading.Event()

            def hold_writer() -> None:
                with native.transaction() as tx:
                    holder_ready.set()
                    release_holder.wait(5)
                    tx.rollback()

            with ThreadPoolExecutor(max_workers=2) as pool:
                holder = pool.submit(hold_writer)
                assert holder_ready.wait(5)
                owned = CancelToken()
                caller = CancelToken()
                combined = owned._with_cancel(caller)
                setting = pool.submit(
                    lambda: native.gate.set("main", [], cancel=combined)
                )
                time.sleep(0.05)
                caller.cancel()
                with pytest.raises(CancelledError):
                    setting.result(timeout=5)
                release_holder.set()
                holder.result(timeout=5)
            assert not owned.cancelled
        await assert_no_owned_threads()

    asyncio.run(run())


@pytest.mark.skipif("ontology" not in FEATURES, reason="requires ontology feature")
def test_ontology_partial_classify_respects_combined_caller_cancellation() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.ontology.edit(
                add=[
                    "Declaration(Class(<http://ex.org/A>))",
                    "Declaration(Class(<http://ex.org/B>))",
                    "SubClassOf(<http://ex.org/B> <http://ex.org/A>)",
                ]
            )
            owned = CancelToken()
            caller = CancelToken()
            caller.cancel()
            combined = owned._with_cancel(caller)
            native = await ds._ensure_open()
            with pytest.raises(CancelledError):
                native.ontology.classify(partial=True, cancel=combined)
            assert not owned.cancelled
        await assert_no_owned_threads()

    asyncio.run(run())


def test_views_wait_built_honors_remaining_timeout_and_cancellation() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            # Verify caller and combined cancellation stop wait_built before waiting.
            caller = CancelToken()
            caller.cancel()
            with pytest.raises(CancelledError):
                await ds.views.wait_built("missing", timeout=5.0, cancel=caller)
            native = await ds._ensure_open()
            combined = CancelToken()._with_cancel(caller)
            with pytest.raises(CancelledError):
                native.views.wait_built("missing", timeout=5.0, cancel=combined)

            # Verify queued wait passes remaining timeout, not the full initial timeout.
            seen_timeouts: list[float] = []

            class SpyViews:
                def wait_built(self, name: str, timeout: float = 60.0, *, cancel=None):
                    seen_timeouts.append(timeout)
                    assert cancel is not None
                    return {"name": name, "ready": True}

            class SpyDataset:
                views = SpyViews()

            orig = ds._ensure_open

            async def slow_open():
                await asyncio.sleep(0.08)
                return SpyDataset()

            ds._ensure_open = slow_open  # type: ignore[method-assign]
            try:
                result = await ds.views.wait_built("items", timeout=0.2)
            finally:
                ds._ensure_open = orig  # type: ignore[method-assign]
            assert result == {"name": "items", "ready": True}
            assert len(seen_timeouts) == 1
            assert seen_timeouts[0] < 0.18
        await assert_no_owned_threads()

    asyncio.run(run())

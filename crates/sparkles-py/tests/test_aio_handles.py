"""Async parity tests for the Dataset handles exposed on sparkles.aio."""

from __future__ import annotations

import asyncio
import json
import threading
import uuid
from pathlib import Path

import pytest
from sparkles import FEATURES, CancelToken, CancelledError, aio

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
        await assert_no_owned_threads()

    asyncio.run(run())

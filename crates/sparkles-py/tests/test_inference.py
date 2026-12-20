"""Query policy, inference overrides and committed view sources."""

import asyncio
from typing import cast

import pytest

from sparkles import (
    FEATURES,
    Dataset,
    InferenceOverrides,
    InferencePolicy,
    NamedNode,
    NotFoundError,
    QuerySolutions,
    QueryTriples,
    SparklesError,
    Triple,
    aio,
)

pytestmark = pytest.mark.skipif("reasoning" not in FEATURES, reason="built without reasoning")

DATA = """
<urn:Student> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Person> .
<urn:a> a <urn:Student> .
"""
PEOPLE = "SELECT ?x WHERE { ?x a <urn:Person> }"
VIEW = """PREFIX view: <urn:x-sparkles:view#>
SELECT ?x WHERE { SERVICE view:read { [] view:name "people" ; view:bind ?x } }"""


def answers(ds, query, expected, **kwargs):
    prepared = ds.prepare(query)
    for rows in (
        ds.select(query, **kwargs),
        ds.select_cursor(query, batch_rows=1, **kwargs),
        prepared.select(**kwargs),
        prepared.select_cursor(batch_rows=1, **kwargs),
    ):
        assert sorted(row["x"].value for row in rows) == expected


def test_materialized_and_on_read_overrides():
    ds = Dataset()
    ds.settings.retention.set(keep_commits=10)
    ds.load(DATA, "ttl")
    ds.reasoning.run("rdfs-simple")
    at = ds.head_commit.seq
    answers(ds, PEOPLE, [])
    answers(ds, PEOPLE, ["urn:a"], include_inferred=True)
    ds.reasoning.set_query_setting({"default": "materialized"})
    ds.update("INSERT DATA { <urn:b> a <urn:Person> }")
    answers(ds, PEOPLE, ["urn:a", "urn:b"])
    answers(ds, PEOPLE, ["urn:b"], include_inferred=False)
    answers(ds, PEOPLE, ["urn:a"], at=at)
    answers(ds, PEOPLE, [], at=at, include_inferred=False)
    ds.reasoning.set_query_setting(None)
    ds.reasoning.rdfs.set(graph="default")
    answers(ds, PEOPLE, ["urn:a", "urn:b"])
    answers(ds, PEOPLE, ["urn:b"], inference={"mode": "off"})
    answers(ds, PEOPLE, [], at=at, include_inferred=False)
    with ds.transaction() as tx:
        inherited = tx.query(PEOPLE)
        asserted = tx.query(PEOPLE, include_inferred=False)
        assert isinstance(inherited, QuerySolutions) and len(list(inherited)) == 2
        assert isinstance(asserted, QuerySolutions) and len(list(asserted)) == 1


def test_asserted_union_at_head_and_history():
    ds = Dataset(union_default_graph=True)
    ds.settings.retention.set(keep_commits=10)
    ds.load(DATA, "ttl")
    ds.update("INSERT DATA { GRAPH <urn:people> { <urn:b> a <urn:Person> } }")
    ds.reasoning.run("rdfs-simple")
    at = ds.head_commit.seq
    ds.update("INSERT DATA { GRAPH <urn:other> { <urn:c> a <urn:Person> } }")
    answers(ds, PEOPLE, ["urn:b", "urn:c"], include_inferred=False)
    answers(ds, PEOPLE, ["urn:b"], at=at, inference={"mode": "off"})


def test_transaction_auto_derives_from_private_changes():
    ds = Dataset()
    ds.load(DATA, "ttl")
    ds.reasoning.run("rdfs-simple")
    ds.reasoning.set_query_setting({"default": "auto", "profile": "rdfs-simple"})
    with ds.transaction() as tx:
        tx.update("INSERT DATA { <urn:b> a <urn:Student> }")
        for override in (None, InferenceOverrides(mode="auto")):
            result = tx.query(PEOPLE, inference=override)
            assert isinstance(result, QuerySolutions)
            assert sorted(row["x"].value for row in result) == ["urn:a", "urn:b"]
        tx.update("DELETE DATA { <urn:a> a <urn:Student> }")
        result = tx.query(PEOPLE)
        assert isinstance(result, QuerySolutions)
        assert [row["x"].value for row in result] == ["urn:b"]


def test_service_view_reads_the_query_commit():
    ds = Dataset()
    ds.settings.retention.set(keep_commits=10)
    ds.load(DATA, "ttl")
    ds.reasoning.rdfs.set(graph="default")
    ds.views.put("people", PEOPLE, wait=30)
    at = ds.head_commit.seq
    answers(ds, VIEW, ["urn:a"])
    ds.update("INSERT DATA { <urn:b> a <urn:Person> }")
    answers(ds, VIEW, ["urn:a", "urn:b"])
    answers(ds, VIEW, ["urn:a"], at=at)
    # The outer query's override leaves the stored view's own inference
    # settings intact, including when rewinding a view that has advanced.
    answers(ds, PEOPLE, [], at=at, include_inferred=False)
    answers(ds, VIEW, ["urn:a"], at=at, include_inferred=False)
    prepared = ds.prepare(VIEW)
    for read in (ds.select, ds.select_cursor):
        with pytest.raises(NotFoundError):
            list(read(VIEW, at=at + 100))
    for read_prepared in (prepared.select, prepared.select_cursor):
        with pytest.raises(NotFoundError):
            list(read_prepared(at=at + 100))
    with ds.transaction() as tx:
        for include in (None, False, True):
            with pytest.raises(SparklesError, match="view"):
                tx.query(VIEW, include_inferred=include)


def test_sparse_policy_query_and_explain():
    ds = Dataset()
    ds.settings.retention.set(keep_commits=10)
    ds.load(DATA, "ttl")
    at = ds.head_commit.seq
    prepared = ds.prepare(PEOPLE)
    assert not list(prepared.select())
    setting = InferencePolicy(default="demand", profile="rdfs-simple", budget={"maxDerived": 100, "maxUnion": 64})
    ds.reasoning.set_query_setting(setting)
    assert ds.reasoning.query_setting() == setting
    assert len(list(prepared.select())) == 1
    ds.update("INSERT DATA { <urn:b> a <urn:Student> }")
    answers(ds, PEOPLE, ["urn:a", "urn:b"])
    overrides = InferenceOverrides(profile="owl-ql")
    answers(ds, PEOPLE, ["urn:a"], at=at, inference=overrides)
    effective = ds.explain(PEOPLE, inference=overrides, at=at)["inference"]
    assert effective == ds.reasoning.effective(inference=overrides)
    assert effective["mode"] == "demand" and effective["profile"] == "owl-ql"
    assert effective["maxDerived"] == 100 and effective["maxUnion"] == 64
    assert ds.reasoning.effective(inference={"mode": "auto"})["profile"] == "rdfs-simple"
    assert ds.reasoning.effective(inference={"profile": "auto"})["mode"] == "demand"
    answers(ds, PEOPLE, [], include_inferred=False)
    for call in (ds.query, ds.explain):
        for bad in [
            {"mode": "off", "profile": "owl-ql"},
            {"mode": "materialized", "maxDerived": 5},
            {"maxDerived": 0},
            {"mode": "classify"},
            {"profile": "no-such-profile"},
        ]:
            with pytest.raises(ValueError):
                call(PEOPLE, inference=cast(InferenceOverrides, bad), at=at)
    describe = "DESCRIBE <urn:a>"
    triples = ds.query(describe, at=at)
    assert isinstance(triples, QueryTriples)
    rdf_type = NamedNode("http://www.w3.org/1999/02/22-rdf-syntax-ns#type")
    assert Triple(NamedNode("urn:a"), rdf_type, NamedNode("urn:Person")) in triples
    inference = ds.explain(describe, at=at)["inference"]
    assert inference["mode"] == "demand" and inference["profile"] == "rdfs-simple"
    with pytest.raises(ValueError):
        ds.reasoning.set_query_setting({"budget": {"maxDerived": 0}})
    assert ds.reasoning.query_setting() == setting
    ds.reasoning.set_query_setting(None)
    assert ds.reasoning.query_setting() is None
    assert not list(prepared.select())


def test_async_policy_and_explicit_off():
    async def check() -> None:
        async with aio.Dataset() as ds:
            await ds.load(DATA, "ttl")
            policy = InferencePolicy(default="demand", profile="rdfs-simple")
            await ds.reasoning.set_query_setting(policy)
            assert await ds.reasoning.query_setting() == policy
            assert len(list(await ds.select(PEOPLE))) == 1
            prepared = await ds.prepare(PEOPLE)
            assert not list(await prepared.select(include_inferred=False))
            plan = await ds.explain(PEOPLE, inference={"mode": "off"})
            assert plan["inference"] == await ds.reasoning.effective(include_inferred=False)

    asyncio.run(check())


@pytest.mark.skipif("ontology" not in FEATURES, reason="built without ontology")
def test_query_auto_does_not_change_ontology_classification():
    ds = Dataset()
    ds.load(DATA, "ttl")
    ds.reasoning.set_query_setting({"default": "auto", "profile": "rdfs-simple"})
    answers(ds, PEOPLE, ["urn:a"])
    assert ds.reasoning.effective()["stale"] == "derive"
    report = ds.ontology.classify(about="urn:Student")
    assert "urn:Person" in report["class"]["superClasses"]

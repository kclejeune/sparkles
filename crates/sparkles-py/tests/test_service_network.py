"""DBpedia cases from rdflib 7.6.0 test/test_sparql/test_service.py.

See rdflib_upstream/LICENSE. Run each query once through the guarded native
store. Preserve upstream endpoints, data assumptions and result assertions.
"""

from __future__ import annotations

import os
from collections.abc import Mapping, Sequence

import pytest
import service_queries as queries
from conftest import optional_dependency

optional_dependency("rdflib")

from rdflib import Graph, Literal, URIRef, Variable
from rdflib.term import Identifier
from sparkles.rdflib import SparklesStore

pytestmark = pytest.mark.skipif(
    os.environ.get("SPARKLES_TEST_NETWORK") != "1" or "CI" in os.environ,
    reason="DBpedia tests require SPARKLES_TEST_NETWORK=1 outside CI",
)


@pytest.fixture
def g() -> Graph:
    return Graph(
        store=SparklesStore(allow_service=True, service_allowlist=["dbpedia.org"])
    )


def test_service(g: Graph) -> None:
    results = g.query(queries.SERVICE)
    assert len(results) == 2

    for r in results:
        assert len(r) == 2


def test_service_with_bind(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_BIND)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_bound_solutions(g: Graph) -> None:
    g.update(queries.BOUND_DATA)
    results = g.query(queries.SERVICE_WITH_BOUND_SOLUTIONS)
    assert len(results) == 1

    for r in results:
        assert len(r) == 3


def test_service_with_values(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_VALUES)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_IMPLICIT_SELECT)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_prefix(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_PREFIX)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_base(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_BASE)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_allcaps(g: Graph) -> None:
    results = g.query(queries.SERVICE_WITH_IMPLICIT_SELECT_AND_ALLCAPS)
    assert len(results) == 3


def freeze_bindings(
    bindings: Sequence[Mapping[Variable, Identifier]],
) -> frozenset[frozenset[tuple[Variable, Identifier]]]:
    result = []
    for binding in bindings:
        result.append(frozenset(((key, value)) for key, value in binding.items()))
    return frozenset(result)


def test_simple_not_null(g: Graph) -> None:
    """Test service returns simple literals not as NULL.

    Issue: https://github.com/RDFLib/rdflib/issues/1278
    """

    results = g.query(queries.SIMPLE_NOT_NULL)
    assert results.bindings[0].get(Variable("o")) == Literal("c")


def test_service_node_types(g: Graph) -> None:
    """Test if SERVICE properly returns different types of nodes:
    - URI;
    - Simple Literal;
    - Literal with datatype ;
    - Literal with language tag .
    """

    results = g.query(queries.SERVICE_NODE_TYPES)

    expected = freeze_bindings(
        [
            {Variable("o"): URIRef("http://example.org/URI")},
            {Variable("o"): Literal("Simple Literal")},
            {
                Variable("o"): Literal(
                    "String Literal",
                    datatype=URIRef("http://www.w3.org/2001/XMLSchema#string"),
                )
            },
            {Variable("o"): Literal("String Language", lang="en")},
        ]
    )
    assert expected == freeze_bindings(results.bindings)

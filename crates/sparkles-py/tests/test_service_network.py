"""DBpedia cases from rdflib 7.6.0 test/test_sparql/test_service.py.

See rdflib_upstream/LICENSE. Run each query once through the guarded native
store. Preserve upstream endpoints, data assumptions and result assertions.
"""

from __future__ import annotations

import os
from collections.abc import Mapping, Sequence

import pytest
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
    q = """
        SELECT ?p ?o
        WHERE {
            SERVICE <http://DBpedia.org/sparql> {
                SELECT ?p ?o
                WHERE {
                    <http://dbpedia.org/resource/John_Lilburne> ?p ?o
                }
            }
        }
        LIMIT 2
    """
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 2


def test_service_with_bind(g: Graph) -> None:
    q = """
        PREFIX dbp: <http://dbpedia.org/property/>
        SELECT ?sameAs ?dbpComment ?subject
        WHERE {
        BIND(<http://dbpedia.org/resource/Category:1614_births> AS ?subject)
        SERVICE <http://DBpedia.org/sparql> {
            SELECT ?sameAs ?dbpComment ?subject
            WHERE {
                <http://dbpedia.org/resource/John_Lilburne>
                    <http://www.w3.org/2002/07/owl#sameAs> ?sameAs ;
                    dbp:caption ?dbpComment ;
                    <http://purl.org/dc/terms/subject> ?subject .
                }
            }
        }
        LIMIT 2
    """
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_bound_solutions(g: Graph) -> None:
    g.update(
        """
        INSERT DATA {
          []
            <http://www.w3.org/2002/07/owl#sameAs> <http://de.dbpedia.org/resource/John_Lilburne> ;
            <http://purl.org/dc/terms/subject> <http://dbpedia.org/resource/Category:1614_births> .
        }
        """
    )
    q = """
            PREFIX dbp: <http://dbpedia.org/property/>
            SELECT ?sameAs ?dbpComment ?subject
            WHERE {
            []
                <http://www.w3.org/2002/07/owl#sameAs> ?sameAs ;
                <http://purl.org/dc/terms/subject> ?subject .

            SERVICE <http://DBpedia.org/sparql> {
                SELECT ?sameAs ?dbpComment ?subject
                WHERE {
                    <http://dbpedia.org/resource/John_Lilburne>
                        <http://www.w3.org/2002/07/owl#sameAs> ?sameAs ;
                        dbp:caption ?dbpComment ;
                        <http://purl.org/dc/terms/subject> ?subject .
                    }
                }
            }
            LIMIT 2
        """
    results = g.query(q)
    assert len(results) == 1

    for r in results:
        assert len(r) == 3


def test_service_with_values(g: Graph) -> None:
    q = """
        PREFIX dbp: <http://dbpedia.org/property/>
        SELECT ?sameAs ?dbpComment ?subject
        WHERE {
            VALUES (?sameAs ?subject) {
                (<http://de.dbpedia.org/resource/John_Lilburne> <http://dbpedia.org/resource/Category:1614_births>) (<https://global.dbpedia.org/id/4t6Fk> <http://dbpedia.org/resource/Category:Levellers>)
            }
            SERVICE <http://DBpedia.org/sparql> {
                SELECT ?sameAs ?dbpComment ?subject
                WHERE {
                    <http://dbpedia.org/resource/John_Lilburne>
                        <http://www.w3.org/2002/07/owl#sameAs> ?sameAs ;
                        dbp:caption ?dbpComment ;
                        <http://purl.org/dc/terms/subject> ?subject .
                }
            }
        }
        LIMIT 2
    """
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select(g: Graph) -> None:
    q = """select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(<http://example.org/a> <http://example.org/b> 1) (<http://example.org/a> <http://example.org/b> 2)}
    }} limit 2"""
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_prefix(g: Graph) -> None:
    q = """prefix ex:<http://example.org/>
    select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(ex:a ex:b 1) (<http://example.org/a> <http://example.org/b> 2)}
    }} limit 2"""
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_base(g: Graph) -> None:
    q = """base <http://example.org/>
    select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(<a> <b> 1) (<a> <b> 2)}
    }} limit 2"""
    results = g.query(q)
    assert len(results) == 2

    for r in results:
        assert len(r) == 3


def test_service_with_implicit_select_and_allcaps(g: Graph) -> None:
    q = """SELECT ?s
    WHERE
    {
      SERVICE <https://dbpedia.org/sparql>
      {
        ?s <http://www.w3.org/2002/07/owl#sameAs> ?sameAs .
      }
    } LIMIT 3"""
    results = g.query(q)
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

    q = """SELECT ?s ?p ?o
WHERE {
    SERVICE <https://DBpedia.org/sparql> {
        VALUES (?s ?p ?o) {(<http://example.org/a> <http://example.org/b> "c")}
    }
}"""
    results = g.query(q)
    assert results.bindings[0].get(Variable("o")) == Literal("c")


def test_service_node_types(g: Graph) -> None:
    """Test if SERVICE properly returns different types of nodes:
    - URI;
    - Simple Literal;
    - Literal with datatype ;
    - Literal with language tag .
    """

    q = """
SELECT ?o
WHERE {
    SERVICE <https://dbpedia.org/sparql> {
        VALUES (?s ?p ?o) {
            (<http://example.org/a> <http://example.org/uri> <http://example.org/URI>)
            (<http://example.org/a> <http://example.org/simpleLiteral> "Simple Literal")
            (<http://example.org/a> <http://example.org/dataType> "String Literal"^^xsd:string)
            (<http://example.org/a> <http://example.org/language> "String Language"@en)
            (<http://example.org/a> <http://example.org/language> "String Language"@en)
        }
    }
    FILTER( ?o IN (<http://example.org/URI>, "Simple Literal", "String Literal"^^xsd:string, "String Language"@en) )
}"""
    results = g.query(q)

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

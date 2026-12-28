"""Queries from rdflib 7.6.0 test/test_sparql/test_service.py. See rdflib_upstream/LICENSE."""

SERVICE = """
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

SERVICE_WITH_BIND = """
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

BOUND_DATA = """
        INSERT DATA {
          []
            <http://www.w3.org/2002/07/owl#sameAs> <http://de.dbpedia.org/resource/John_Lilburne> ;
            <http://purl.org/dc/terms/subject> <http://dbpedia.org/resource/Category:1614_births> .
        }
        """

SERVICE_WITH_BOUND_SOLUTIONS = """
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

SERVICE_WITH_VALUES = """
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

SERVICE_WITH_IMPLICIT_SELECT = """select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(<http://example.org/a> <http://example.org/b> 1) (<http://example.org/a> <http://example.org/b> 2)}
    }} limit 2"""

SERVICE_WITH_IMPLICIT_SELECT_AND_PREFIX = """prefix ex:<http://example.org/>
    select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(ex:a ex:b 1) (<http://example.org/a> <http://example.org/b> 2)}
    }} limit 2"""

SERVICE_WITH_IMPLICIT_SELECT_AND_BASE = """base <http://example.org/>
    select ?s ?p ?o
    where
    {
      service <https://DBpedia.org/sparql>
    {
      values (?s ?p ?o) {(<a> <b> 1) (<a> <b> 2)}
    }} limit 2"""

SERVICE_WITH_IMPLICIT_SELECT_AND_ALLCAPS = """SELECT ?s
    WHERE
    {
      SERVICE <https://dbpedia.org/sparql>
      {
        ?s <http://www.w3.org/2002/07/owl#sameAs> ?sameAs .
      }
    } LIMIT 3"""

SIMPLE_NOT_NULL = """SELECT ?s ?p ?o
WHERE {
    SERVICE <https://DBpedia.org/sparql> {
        VALUES (?s ?p ?o) {(<http://example.org/a> <http://example.org/b> "c")}
    }
}"""

SERVICE_NODE_TYPES = """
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

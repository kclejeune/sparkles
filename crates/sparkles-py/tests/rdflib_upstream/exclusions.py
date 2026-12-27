"""The upstream rdflib tests that assert something other than the store contract.

Each entry names one test, or all parameters of one test, and says why it differs. The
plugin runs them as strict expected failures. A test that upstream itself marks as an
expected failure is not listed.
"""

from __future__ import annotations

_XSD_STRING = (
    'RDF 1.1 makes "a" and "a"^^xsd:string one term. rdflib keeps them apart, and Sparkles '
    "returns the plain form."
)
_AGGREGATES = (
    "rdflib leaves unbound values out of an aggregate. Sparkles follows Jena, where they are "
    "errors. The aggregate_errors setting of the dataset chooses the reading."
)
_DURATIONS = "The difference of two dateTimes is an xsd:dayTimeDuration in XPath, and an xsd:duration in rdflib."
_GRAPH = "test/test_graph/test_graph.py::"
_SPARQL = "test/test_sparql/"
_CASTS = "test/test_issues/test_issue274.py::"

EXCLUDED: dict[str, str] = {
    _GRAPH + "test_guess_format_for_parse_http[None-file3-None-expected_result3]": (
        "The test parses RDF/XML as Turtle and expects rdflib's BadSyntax. Sparkles refuses the "
        "first misread triple, whose IRI holds spaces, with a ValueError before that."
    ),
    _GRAPH + "test_guess_format_for_parse_http[Sparkles-file3-None-expected_result3]": (
        "As for the default store in the entry above."
    ),
    "test/test_graph/test_diff.py::test_assert_sets_equal[test_case0]": (
        "The data has a blank node as a predicate, which RDF does not allow."
    ),
    _SPARQL + "test_agg_undef.py::test_aggregates[template_tst-SUM-0-42]": _AGGREGATES,
    _SPARQL + "test_agg_undef.py::test_aggregates[template_tst-MIN-None-42]": _AGGREGATES,
    _SPARQL + "test_agg_undef.py::test_aggregates[template_tst-MAX-None-42]": _AGGREGATES,
    _SPARQL + "test_agg_undef.py::test_aggregates[template_tst-GROUP_CONCAT--42]": _AGGREGATES,
    _SPARQL + "test_datetime_processing.py::test_datetime_datetime_subs": _DURATIONS,
    _SPARQL + "test_datetime_processing.py::test_datetime_datetime_subs_issue": _DURATIONS,
    _SPARQL + "test_datetime_processing.py::test_datetime_duration_subs": (
        "The test expects the date 2000-10-30 minus P3DT1H15M to be 2000-10-27. XPath's "
        "op:subtract-dayTimeDuration-from-date subtracts from midnight and gives 2000-10-26."
    ),
    _SPARQL + "test_sparql.py::test_operator_exception[len+TypeError]": (
        "The test replaces a private function of rdflib's evaluator, which does not run here."
    ),
    _SPARQL + "test_sparql.py::test_operator_exception[len+RuntimeError]": "As for the entry above.",
    _SPARQL + "test_sparql.py::test_operator_exception[list+RuntimeError]": "As for the entry above.",
    _CASTS + "test_cast_string_to_string": _XSD_STRING,
    _CASTS + "test_cast_int_to_string": _XSD_STRING,
    _CASTS + "test_cast_float_to_string": _XSD_STRING,
    _CASTS + "test_cast_bool_to_string": _XSD_STRING,
    _CASTS + "test_cast_iri_to_string": _XSD_STRING,
    _CASTS + "test_cast_string_to_bool": (
        'XML Schema has no boolean "TRUE", so the cast is an error. rdflib ignores the case.'
    ),
}

"""The ontology handle (spec F21 Phase 2): summaries, axioms, checks, edits and diffs."""

from __future__ import annotations

import pytest
import sparkles

pytestmark = pytest.mark.skipif(
    "ontology" not in sparkles.FEATURES, reason="built without the ontology handle"
)

EX = "http://ex.org/"
PREFIXES = """PREFIX : <http://ex.org/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
"""
BODY = """:o a owl:Ontology . :Professor a owl:Class . :Course a owl:Class .
:teaches a owl:ObjectProperty .
:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :teaches ;
                             owl:someValuesFrom :Course ] .
:ann a :Professor ."""
A1 = f"SubClassOf(<{EX}Professor> ObjectSomeValuesFrom(<{EX}teaches> <{EX}Course>))"


@pytest.fixture
def ds(tmp_path) -> sparkles.Dataset:
    # on disk, so that the diff can read the earlier commit
    d = sparkles.Dataset(str(tmp_path / "db"))
    d.update(f"{PREFIXES} INSERT DATA {{ {BODY} }}")
    return d


def test_axioms_are_frozen_values_with_structural_equality() -> None:
    a = sparkles.Axiom(A1)
    b = sparkles.Axiom.parse(
        "SubClassOf(ex:Professor ObjectSomeValuesFrom(ex:teaches ex:Course))",
        prefixes={"ex": EX},
    )
    assert a == b and hash(a) == hash(b)
    assert len({a, b}) == 1
    assert str(a) == A1
    assert a.type == "SubClassOf"
    assert sparkles.Axiom.from_json(a.json()) == a
    assert a.mentions(EX + "teaches")
    assert a.ofn({"ex": EX}).startswith("SubClassOf(ex:Professor")
    with pytest.raises(AttributeError):
        a.x = 1  # type: ignore[attr-defined]
    with pytest.raises(ValueError):
        sparkles.Axiom("SubClassOf(")
    with pytest.raises(ValueError):
        sparkles.Axiom.from_json({"type": "DisjointClasses", "classes": [EX + "A"]})


def test_kept_classification_reads_pages_without_computing(ds: sparkles.Dataset) -> None:
    onto = ds.ontology
    assert onto.kept_classification()["status"] == "unavailable"
    onto.edit(add=[f"EquivalentClasses(<{EX}Professor> <{EX}AliasA> <{EX}AliasB>)"])
    for invalid in [
        {"projection": "unknown"}, {"about": None},
        {"limit": 0}, {"limit": 1001}, {"nodes": True}, {"offset": 1}, {"target": "urn:out"},
    ]:
        args = {"projection": "frame", "about": EX + "Professor", **invalid}
        with pytest.raises(sparkles.InvalidInputError):
            onto.classify(**args)
        assert onto.kept_classification()["status"] == "unavailable"
    # The existing native IRI adapter rejects relative strings before wire dispatch.
    with pytest.raises(
        ValueError,
        match=r"^invalid IRI <relative>: No scheme found in an absolute IRI$",
    ) as invalid_iri:
        onto.classify(projection="frame", about="relative")
    assert type(invalid_iri.value) is ValueError
    assert onto.kept_classification()["status"] == "unavailable"
    cancel = sparkles.CancelToken()
    cancel.cancel()
    with pytest.raises(sparkles.CancelledError):
        onto.kept_classification(cancel=cancel)
    # the dataset keeps the classification of the terminology alone
    frame = onto.classify(projection="frame", about=EX + "Professor", limit=1, assertions=False)
    assert "class" not in frame and "nodes" not in frame
    assert frame["frame"]["equivalents"]["truncated"]
    assert frame["frame"]["retention"]["kept"]
    status = onto.kept_classification(about=EX + "Professor")
    assert status["status"] == "available" and status["entity"]["present"]
    pin = {"at": status["commit"], "result_id": status["result"]["resultId"]}
    inferred = onto.axioms(classification="kept", **pin)
    assert inferred["source"] == "keptClassification"
    assert inferred["result"]["resultId"] == pin["result_id"]
    entity = onto.entity(EX + "Professor", classification="kept", **pin)
    assert entity["classification"]["status"] == "available"
    first = onto.kept_classification(part="equivalents", about=EX + "Professor", limit=1, **pin)
    last = onto.kept_classification(part="equivalents", about=EX + "Professor", limit=1, offset=first["page"]["nextOffset"], **pin)
    assert [first["page"]["items"][0]["iri"], last["page"]["items"][0]["iri"]] == [EX + "AliasA", EX + "AliasB"]
    assert last["page"]["nextOffset"] is None
    assert last["result"] == status["result"]


def test_summary_and_axioms(ds: sparkles.Dataset) -> None:
    s = ds.ontology.summary()
    assert s["header"]["iri"] == EX + "o"
    assert s["axioms"]["SubClassOf"] == 1
    head = ds.ontology.summary(view="head")
    assert head["view"] == "head"
    assert head["header"] == s["header"] and head["entities"] == s["entities"]
    assert head["commit"] == s["commit"] and "axioms" not in head
    with pytest.raises(ValueError):
        ds.ontology.summary(view="light")
    page = ds.ontology.axioms(type="SubClassOf")
    assert page["total"] == 1
    entry = page["axioms"][0]
    assert entry["axiom"] == sparkles.Axiom(A1)
    assert entry["graph"] == "default"
    # assertions stream from the store when asked
    about = ds.ontology.axioms(about=EX + "ann", assertions=True)
    assert [e["type"] for e in about["axioms"]] == ["ClassAssertion"]
    with pytest.raises(sparkles.NotFoundError):
        ds.ontology.axioms(about=EX + "nobody")
    paged = ds.ontology.axioms(limit=1)
    assert len(paged["axioms"]) == 1 and paged["next"] == 1


def test_checks(ds: sparkles.Dataset) -> None:
    r = ds.ontology.check(profiles=["el", "ql"])
    assert [x["profile"] for x in r["reports"]] == ["el", "ql"]
    assert r["conforms"]


def test_edits_and_diffs(ds: sparkles.Dataset) -> None:
    head = ds.ontology.summary()["commit"]
    done = ds.ontology.edit(
        remove=[sparkles.Axiom(A1)], add=f"SubClassOf(<{EX}Course> owl:Thing)"
    )
    assert done["removed"] == 1 and done["added"] == 1 and done["committed"]
    assert sparkles.Axiom(A1) not in [
        e["axiom"] for e in ds.ontology.axioms()["axioms"]
    ]
    d = ds.ontology.diff(head)
    assert d["addedCount"] == 1 and d["removedCount"] == 1
    assert d["removed"][0]["axiom"] == sparkles.Axiom(A1)
    gone = ds.ontology.remove_entity(EX + "Course")
    assert gone["removed"] >= 1
    with pytest.raises(ValueError):
        ds.ontology.edit()
    with pytest.raises(TypeError):
        ds.ontology.edit(add=[3])


@pytest.mark.skipif(
    "reasoning" not in sparkles.FEATURES, reason="built without reasoning"
)
def test_inferred_views() -> None:
    d = sparkles.Dataset()
    d.update(
        f"""{PREFIXES} INSERT DATA {{ :A a owl:Class . :B a owl:Class . :C a owl:Class .
        :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . }}"""
    )
    a_c = sparkles.Axiom(f"SubClassOf(<{EX}A> <{EX}C>)")
    plain = d.ontology.axioms(type="SubClassOf", inferences=True)
    assert plain["inferences"] == {"included": False}
    d.reasoning.run(profile="rdfs")
    inferred = d.ontology.axioms(type="SubClassOf", inferences=True, limit=1000)
    assert (
        inferred["inferences"]["included"] and inferred["inferences"]["stale"] is False
    )
    assert a_c in [e["axiom"] for e in inferred["axioms"]]
    assert a_c not in [
        e["axiom"] for e in d.ontology.axioms(type="SubClassOf")["axioms"]
    ]


def test_strict_materialized_browse_and_kept_hierarchy_sources() -> None:
    d = sparkles.Dataset()
    d.update(f"""{PREFIXES} INSERT DATA {{
        :A a owl:Class; rdfs:subClassOf :B . :B a owl:Class; rdfs:subClassOf :C . :C a owl:Class .
        :p a owl:ObjectProperty; rdfs:subPropertyOf :q .
        :q a owl:ObjectProperty; rdfs:subPropertyOf :r . :r a owl:ObjectProperty .
        :i a owl:NamedIndividual, :A . }}""")
    # the dataset keeps the classification of the terminology alone
    d.ontology.classify(threads=1, assertions=False)
    before = d.head_commit.seq
    roots = d.ontology.kept_classification(part="roots", at=before)
    child = d.ontology.kept_classification(part="children", about=EX + "C", at=before,
        result_id=roots["result"]["resultId"])
    assert [row["iri"] for row in child["page"]["items"]] == [EX + "B"]
    d.reasoning.run(profile="rdfs")
    at = d.head_commit.seq
    page = d.ontology.hierarchy(EX + "r", kind="objectProperty", inferences=True, at=at)
    assert [row["iri"] for row in page["children"]] == [EX + "q"]
    source = page["inferenceSource"]
    assert source["profile"] == "rdfs" and source["producerCommit"] == at
    types = d.ontology.individuals(iri=EX + "i", inferences=True, at=at, source_id=source["sourceId"])
    assert {row["iri"] for row in types["individuals"][0]["types"]} >= {EX + "A", EX + "B", EX + "C"}
    frame = d.ontology.term(EX + "i", inferences=True, at=at, source_id=source["sourceId"])
    assert frame["inferenceSource"] == source
    assert any(row["graph"] == "urn:x-sparkles:inferred" and EX + "C" in row["ofn"] for row in frame["axioms"])
    assert d.head_commit.seq == at
    d.reasoning.clear()
    with pytest.raises(sparkles.NotFoundError):
        d.ontology.hierarchy(inferences=True, at=at, source_id=source["sourceId"])


# --------------------------------------------------- roadmap item 540: accessors ----


def test_entities_and_entity_accessors(ds: sparkles.Dataset) -> None:
    page = ds.ontology.entities(kind="Class")
    assert {e["iri"] for e in page["entities"]} == {EX + "Professor", EX + "Course"}
    assert page["total"] == 2 and page["next"] is None
    both = ds.ontology.entities(kind=["Class", "ObjectProperty"], limit=1)
    assert both["total"] == 3 and both["next"] == 1
    prof = ds.ontology.entity(EX + "Professor")
    assert prof["kinds"] == ["Class"]
    (sup,) = prof["class"]["superClasses"]
    assert sup["expression"]["type"] == "ObjectSomeValuesFrom"
    assert prof["class"]["instances"] == []
    # the class assertion of :ann stays in the store until assertions are asked for
    streamed = ds.ontology.entity(sparkles.NamedNode(EX + "Professor"), assertions=True)
    assert [i["expression"] for i in streamed["class"]["instances"]] == [EX + "ann"]
    teaches = ds.ontology.entity(EX + "teaches", kind="ObjectProperty")
    assert teaches["objectProperty"]["domains"] == []
    with pytest.raises(sparkles.NotFoundError):
        ds.ontology.entity(EX + "teaches", kind="Class")
    with pytest.raises(sparkles.NotFoundError):
        ds.ontology.entity(EX + "nothing")


def test_individual_accessors_stream_assertions(ds: sparkles.Dataset) -> None:
    ds.update(
        f"{PREFIXES} INSERT DATA {{ :ann a owl:NamedIndividual ; :teaches :bob . }}"
    )
    ann = ds.ontology.entity(EX + "ann", assertions=True)
    ind = ann["namedIndividual"]
    assert [t["expression"] for t in ind["types"]] == [EX + "Professor"]
    (pa,) = ind["assertions"]
    assert isinstance(pa["axiom"], sparkles.Axiom)
    assert pa["type"] == "ObjectPropertyAssertion"
    assert ds.ontology.entity(EX + "ann")["namedIndividual"]["types"] == []


# ------------------------------------------ roadmap item 540: typed constructors ----


def test_numeric_literals_take_xml_schema_lexical_forms() -> None:
    from sparkles import owl

    xsd = "http://www.w3.org/2001/XMLSchema#"
    assert owl.Literal(float("inf")) == {"@value": "INF", "@type": xsd + "double"}
    assert owl.Literal(float("-inf"))["@value"] == "-INF"
    assert owl.Literal(float("nan"))["@value"] == "NaN"
    assert owl.Literal(10**21) == {"@value": "1" + "0" * 21, "@type": xsd + "integer"}
    assert owl.Literal(float("inf"), datatype=xsd + "float")["@value"] == "INF"


def test_typed_constructors_build_axioms() -> None:
    from sparkles import owl

    ax = owl.SubClassOf(
        owl.Class(EX + "Professor"),
        owl.ObjectSomeValuesFrom(
            owl.ObjectProperty(EX + "teaches"), owl.Class(EX + "Course")
        ),
    )
    assert ax == sparkles.Axiom(A1)
    assert owl.Declaration(owl.Class(EX + "A")) == sparkles.Axiom(
        f"Declaration(Class(<{EX}A>))"
    )
    labelled = owl.AnnotationAssertion(
        "http://www.w3.org/2000/01/rdf-schema#label", sparkles.NamedNode(EX + "A"), "A"
    )
    assert str(labelled) == f'AnnotationAssertion(rdfs:label <{EX}A> "A")'
    seen = owl.AnnotationAssertion(
        "http://www.w3.org/2000/01/rdf-schema#seeAlso", EX + "A", owl.IRI(EX + "B")
    )
    assert str(seen) == f"AnnotationAssertion(rdfs:seeAlso <{EX}A> <{EX}B>)"
    xsd = owl.XSD
    cases = [
        (
            owl.EquivalentClasses(
                EX + "A",
                owl.ObjectIntersectionOf(EX + "B", owl.ObjectComplementOf(EX + "C")),
            ),
            f"EquivalentClasses(<{EX}A> ObjectIntersectionOf(<{EX}B> ObjectComplementOf(<{EX}C>)))",
        ),
        (
            owl.DisjointUnion(EX + "A", EX + "B", EX + "C"),
            f"DisjointUnion(<{EX}A> <{EX}B> <{EX}C>)",
        ),
        (
            owl.SubObjectPropertyOf(
                owl.ObjectPropertyChain(EX + "p", EX + "q"), EX + "r"
            ),
            f"SubObjectPropertyOf(ObjectPropertyChain(<{EX}p> <{EX}q>) <{EX}r>)",
        ),
        (
            owl.InverseObjectProperties(EX + "p", owl.ObjectInverseOf(EX + "q")),
            f"InverseObjectProperties(<{EX}p> ObjectInverseOf(<{EX}q>))",
        ),
        (owl.TransitiveObjectProperty(EX + "p"), f"TransitiveObjectProperty(<{EX}p>)"),
        (
            owl.DataPropertyRange(
                EX + "d",
                owl.DatatypeRestriction(xsd + "integer", (xsd + "minInclusive", 5)),
            ),
            f'DataPropertyRange(<{EX}d> DatatypeRestriction(xsd:integer xsd:minInclusive "5"^^xsd:integer))',
        ),
        (
            owl.SubClassOf(EX + "A", owl.ObjectMaxCardinality(1, EX + "p", EX + "B")),
            f"SubClassOf(<{EX}A> ObjectMaxCardinality(1 <{EX}p> <{EX}B>))",
        ),
        (
            owl.SubClassOf(
                EX + "A",
                owl.DataSomeValuesFrom(EX + "d", owl.DataOneOf(True, 2.5, "x")),
            ),
            f'SubClassOf(<{EX}A> DataSomeValuesFrom(<{EX}d> DataOneOf("2.5"^^xsd:double "true"^^xsd:boolean "x")))',
        ),
        (
            owl.HasKey(EX + "A", [EX + "p"], [EX + "d"]),
            f"HasKey(<{EX}A> (<{EX}p>) (<{EX}d>))",
        ),
        (
            owl.DataPropertyAssertion(
                EX + "d", owl.AnonymousIndividual("x"), owl.Literal("chat", lang="fr")
            ),
            f'DataPropertyAssertion(<{EX}d> _:x "chat"@fr)',
        ),
        (
            owl.NegativeObjectPropertyAssertion(EX + "p", EX + "a", EX + "b"),
            f"NegativeObjectPropertyAssertion(<{EX}p> <{EX}a> <{EX}b>)",
        ),
    ]
    for ax, ofn in cases:
        assert ax == sparkles.Axiom(ofn), (str(ax), ofn)
    annotated = owl.SubClassOf(
        EX + "A",
        EX + "B",
        annotations=[
            owl.Annotation(
                owl.IRI("http://www.w3.org/2000/01/rdf-schema#comment"), "why"
            )
        ],
    )
    assert annotated.json()["annotations"][0]["value"] == {"@value": "why"}
    with pytest.raises(ValueError):
        owl.DisjointClasses(EX + "A")
    with pytest.raises(TypeError):
        owl.Declaration(EX + "A")


def test_every_axiom_type_has_a_constructor() -> None:
    from sparkles import owl

    names = {
        "Declaration",
        "SubClassOf",
        "EquivalentClasses",
        "DisjointClasses",
        "DisjointUnion",
        "SubObjectPropertyOf",
        "EquivalentObjectProperties",
        "DisjointObjectProperties",
        "InverseObjectProperties",
        "ObjectPropertyDomain",
        "ObjectPropertyRange",
        "FunctionalObjectProperty",
        "InverseFunctionalObjectProperty",
        "ReflexiveObjectProperty",
        "IrreflexiveObjectProperty",
        "SymmetricObjectProperty",
        "AsymmetricObjectProperty",
        "TransitiveObjectProperty",
        "SubDataPropertyOf",
        "EquivalentDataProperties",
        "DisjointDataProperties",
        "DataPropertyDomain",
        "DataPropertyRange",
        "FunctionalDataProperty",
        "DatatypeDefinition",
        "HasKey",
        "SameIndividual",
        "DifferentIndividuals",
        "ClassAssertion",
        "ObjectPropertyAssertion",
        "NegativeObjectPropertyAssertion",
        "DataPropertyAssertion",
        "NegativeDataPropertyAssertion",
        "AnnotationAssertion",
        "SubAnnotationPropertyOf",
        "AnnotationPropertyDomain",
        "AnnotationPropertyRange",
    }
    assert len(names) == 37
    assert names <= set(owl.__all__)


def test_an_edit_takes_constructed_axioms(ds: sparkles.Dataset) -> None:
    from sparkles import owl

    done = ds.ontology.edit(
        add=[owl.SubClassOf(owl.Class(EX + "Course"), owl.Class(EX + "Event"))]
    )
    assert done["added"] >= 1
    course = ds.ontology.entity(EX + "Course")
    assert [c["expression"] for c in course["class"]["superClasses"]] == [EX + "Event"]


def test_classify(ds: sparkles.Dataset) -> None:
    ds.update(
        f"{PREFIXES} INSERT DATA {{ :FullProfessor rdfs:subClassOf :Professor . "
        ":Teacher a owl:Class ; owl:equivalentClass [ a owl:Restriction ; "
        "owl:onProperty :teaches ; owl:someValuesFrom :Course ] . }"
    )
    # the default reads the class assertion of :ann with the terminology
    full = ds.ontology.classify()
    assert full["complete"] and full["consistency"] == "consistent"
    assert full["classificationSource"]["producer"]["assertions"]
    r = ds.ontology.classify(about=EX + "FullProfessor", assertions=False)
    # the terminology alone leaves out the class assertion of :ann
    assert r["consistent"] and not r["complete"] and r["completeForTaken"]
    assert r["consistency"] == "unknown"
    assert not r["reused"]
    assert EX + "Teacher" in r["class"]["superClasses"]
    # The two modes retain and reuse independent results.
    again = ds.ontology.classify(assertions=False)
    assert again["reused"] and again["resultId"] == r["resultId"]
    again = ds.ontology.classify()
    assert again["reused"] and again["resultId"] == full["resultId"]
    kept_terms = ds.ontology.kept_classification()
    kept_full = ds.ontology.kept_classification(assertions=True)
    assert kept_terms["result"]["resultId"] == r["resultId"]
    assert kept_full["result"]["resultId"] == full["resultId"]
    page = ds.ontology.classify(nodes=True, limit=2)
    assert len(page["nodes"]) == 2 and page["next"] == 2
    with pytest.raises(sparkles.NotFoundError):
        ds.ontology.classify(about=EX + "Nobody")
    written = ds.ontology.classify(target=EX + "taxonomy", message="classified")
    assert written["written"]["committed"]
    sub = f"SubClassOf(<{EX}Professor> <{EX}Teacher>)"
    assert sparkles.Axiom(sub) in [
        e["axiom"] for e in ds.ontology.axioms(EX + "taxonomy")["axioms"]
    ]


def test_classify_strict_refuses_what_it_leaves_out(ds: sparkles.Dataset) -> None:
    # a maximum on a transitive property, which OWL 2 DL does not allow and the
    # classifier leaves out, now that it counts by default
    ds.update(
        f"{PREFIXES} INSERT DATA {{ :knows a owl:ObjectProperty , owl:TransitiveProperty . "
        ":X rdfs:subClassOf [ a owl:Restriction ; "
        "owl:onProperty :knows ; owl:maxCardinality 2 ] . }"
    )
    r = ds.ontology.classify()
    assert not r["complete"] and r["completeForTaken"] and not r["partial"]
    assert r["excludedCount"] >= 1
    with pytest.raises(sparkles.UnsupportedError) as e:
        ds.ontology.classify(strict=True)
    assert "maxCardinality" in str(e.value) or "ObjectMaxCardinality" in str(e.value)



def test_classify_lists_the_triples_that_map_to_no_axiom(ds: sparkles.Dataset) -> None:
    # the domain of a property that nothing declares maps to no axiom
    ds.update(f"{PREFIXES} INSERT DATA {{ :undeclared rdfs:domain :Teacher . }}")
    r = ds.ontology.classify()
    assert not r["complete"] and r["stats"]["unmapped"] == 1
    assert r["unmappedTriples"] == [
        {
            "subject": f"<{EX}undeclared>",
            "predicate": "<http://www.w3.org/2000/01/rdf-schema#domain>",
            "object": f"<{EX}Teacher>",
        }
    ]
    assert r["unmappedTruncated"] is False
    with pytest.raises(sparkles.UnsupportedError) as e:
        ds.ontology.classify(strict=True)
    assert "map to no axiom" in str(e.value) and f"<{EX}undeclared>" in str(e.value)

def cases(n: int, inconsistent: bool) -> str:
    """Item 603's cases, as the Rust tests write them: a classification that the
    disjunctive rules take, long enough that a deadline stops it part way."""

    def some(p: str, c: str) -> str:
        return f"[ a owl:Restriction ; owl:onProperty {p} ; owl:someValuesFrom {c} ]"

    out = [":r a owl:ObjectProperty . :s a owl:ObjectProperty ."]
    for i in range(n):
        b, d = (7 * i + 3) % n, (13 * i + 5) % n
        out.append(
            f":C{i} a owl:Class ; rdfs:subClassOf [ owl:unionOf ( :B{i} :E{i} ) ] . "
            f":B{i} rdfs:subClassOf :K{i} , :C{b} . :E{i} rdfs:subClassOf :K{i} . "
            f":K{i} rdfs:subClassOf {some(':r', f':C{d}')} . "
            f":E{i} rdfs:subClassOf [ a owl:Restriction ; "
            f"owl:onProperty [ owl:inverseOf :r ] ; owl:allValuesFrom :F{d} ] . "
            f"{some(':r', f':F{i}')} rdfs:subClassOf :G{b} ."
        )
    if inconsistent:
        out.append(
            f"owl:Thing rdfs:subClassOf {some(':s', '[ owl:unionOf ( :N1 :N2 ) ]')} . "
            ":N1 rdfs:subClassOf owl:Nothing . :N2 rdfs:subClassOf :N3 . "
            ":N3 owl:disjointWith :N2 ."
        )
    return "\n".join(out)


def check_deadline_answer(r: dict, full: dict, want: str) -> str | None:
    """Check the answer `r` of a classification under a deadline against the full run
    `full`, whose consistency is `want`, and return the consistency of a partial answer.

    A deadline that stops the modules' pass after the saturation answers in full for the
    axioms the run took, with every class open and the consistency unknown. Such an
    answer is not partial and not complete, and `stats.coverageStopped` marks it."""
    assert r["classes"] == full["classes"]
    assert r["incompleteCount"] == len(r["incomplete"])
    if not r["partial"]:
        if r["stats"]["coverageStopped"]:
            assert not r["complete"], "a stopped modules' pass is presented as complete"
            assert r["consistency"] == "unknown"
            assert len(r["incomplete"]) + 2 >= r["classes"]
            return None
        assert r["complete"] and r["consistency"] == want
        return None
    assert not r["complete"], "a partial answer is presented as complete"
    assert r["consistency"] in (want, "unknown")
    if r["consistency"] == "unknown":
        assert len(r["incomplete"]) + 2 >= r["classes"]
    return r["consistency"]


def test_a_stopped_modules_pass_is_answered_but_not_partial() -> None:
    """The answer of a deadline that falls in the modules' pass, after the saturation,
    which the deadline ladder of `partial_answers` reaches by timing alone."""
    body = f"{PREFIXES} INSERT DATA {{ {cases(20, True)} }}"
    d = sparkles.Dataset()
    d.update(body)
    full = d.ontology.classify(partial=True, threads=1, limit=10000)
    assert full["complete"] and not full["partial"] and not full["stats"]["coverageStopped"]
    assert check_deadline_answer(full, full, "inconsistent") is None
    # every class but owl:Thing and owl:Nothing is open
    names = [f"{EX}open{i}" for i in range(full["classes"] - 2)]
    stopped = {
        **full,
        "complete": False,
        "consistency": "unknown",
        "incomplete": names,
        "incompleteCount": len(names),
        "stats": {**full["stats"], "coverageStopped": True},
    }
    assert check_deadline_answer(stopped, full, "inconsistent") is None
    with pytest.raises(AssertionError, match="presented as complete"):
        check_deadline_answer({**stopped, "complete": True}, full, "inconsistent")
    with pytest.raises(AssertionError):
        check_deadline_answer({**stopped, "consistency": "inconsistent"}, full, "inconsistent")


def partial_answers(inconsistent: bool) -> list[str]:
    """Classify the cases under deadlines that find the saturation, check every answer and
    return the consistencies of the partial ones.

    The deadlines rise by a few percent from a short one until one gives an answer instead
    of a timeout, which has run out in the saturation, since that is the first part of a
    run that can stop with an answer. The step may be longer than the saturation, so the
    time between the last timeout and that answer is halved until the deadlines are a
    millisecond apart. The deadlines go on until twenty have answered. A ladder fixed from
    the time of a full run misses a saturation of some milliseconds on a loaded machine."""
    import time

    body = f"{PREFIXES} INSERT DATA {{ {cases(300, inconsistent)} }}"
    full_ds = sparkles.Dataset()
    full_ds.update(body)
    t = time.perf_counter()
    full = full_ds.ontology.classify(partial=True, threads=1, limit=10000)
    took = time.perf_counter() - t
    want = "inconsistent" if inconsistent else "consistent"
    assert full["complete"] and not full["partial"]
    assert (full["consistency"], full["tier"]) == (want, "disjunctive")
    assert full["incomplete"] == [] and full["incompleteCount"] == 0
    seen: list[str] = []
    answered = 0

    def answers(timeout: float) -> bool:
        nonlocal answered
        # a dataset of its own, whose read of the ontology takes as long as the full run's
        d = sparkles.Dataset()
        d.update(body)
        try:
            r = d.ontology.classify(partial=True, threads=1, limit=10000, timeout=timeout)
        except sparkles.QueryTimeoutError:
            return False
        answered += 1
        c = check_deadline_answer(r, full, want)
        if c is not None:
            seen.append(c)
        return True

    def after(ms: int) -> int:
        return ms + max(1, round(0.08 * ms))

    limit = round(20 * took * 1000)
    lo, ms = 0, 2
    while ms < limit and not answers(ms / 1000):
        lo, ms = ms, after(ms)
    hi = ms
    while hi - lo > 1:
        mid = (lo + hi) // 2
        if answers(mid / 1000):
            hi = mid
        else:
            lo = mid
    while answered < 20 and ms < limit:
        ms = after(ms)
        answers(ms / 1000)
    return seen


def test_classify_answers_in_part_under_a_deadline(ds: sparkles.Dataset) -> None:
    assert partial_answers(False), "no deadline gave a partial answer"
    r = ds.ontology.classify(partial=True, expansion="eager", assertions=True)
    assert r["complete"] and not r["partial"] and r["consistency"] == "consistent"
    assert r["tier"] == "el" and r["incomplete"] == []
    with pytest.raises(ValueError):
        ds.ontology.classify(partial=True, target=EX + "taxonomy")
    with pytest.raises(ValueError):
        ds.ontology.classify(expansion="greedy")


def test_classify_answers_in_part_when_its_token_is_cancelled() -> None:
    import threading

    # Only saturation can return a partial answer. If cancellation interrupted
    # setup, give it more time. If the timer woke too late, widen the saturation
    # window with more cases. Each attempt needs an unclassified dataset.
    delay = 0.02
    for size in (300, 600, 1200, 2400):
        body = f"{PREFIXES} INSERT DATA {{ {cases(size, False)} }}"
        while delay <= 5.0:
            fresh = sparkles.Dataset()
            fresh.update(body)
            token = sparkles.CancelToken()
            timer = threading.Timer(delay, token.cancel)
            timer.start()
            try:
                r = fresh.ontology.classify(partial=True, threads=1, cancel=token)
            except sparkles.CancelledError:
                delay *= 1.5
                continue
            finally:
                timer.cancel()
                timer.join()
            if r["partial"]:
                assert token.cancelled and not r["complete"]
                return
            break
    pytest.fail(f"no cancellation gave a partial answer (last delay {delay:.3f}s)")


def test_classify_leaves_the_consistency_unknown_when_stopped_early() -> None:
    assert "unknown" in partial_answers(True)


def test_manchester_and_dl_query(ds: sparkles.Dataset) -> None:
    ds.update(f'{PREFIXES} INSERT DATA {{ :Course rdfs:label "Course unit" . }}')
    p = ds.ontology.parse("teaches some 'Course unit'")
    assert p["value"] == {
        "type": "ObjectSomeValuesFrom",
        "property": EX + "teaches",
        "class": EX + "Course",
    }
    ax = ds.ontology.parse("Professor SubClassOf teaches some Course", as_="axiom")
    assert ax["value"]["type"] == "SubClassOf"
    with pytest.raises(sparkles.InvalidInputError, match="Lecture") as e:
        ds.ontology.parse("teaches some Lecture")
    assert isinstance(e.value, ValueError)
    assert (e.value.reason, e.value.start, e.value.end) == ("unknown", 13, 20)
    assert e.value.candidates == []
    r = ds.ontology.dl_query("teaches some Course", answers=["subclasses", "instances"])
    assert r["reasoning"]["engine"] == "el" and r["reasoning"]["complete"]
    assert r["subclasses"] == [EX + "Professor"]
    assert r["instances"] == [EX + "ann"]
    j = ds.ontology.dl_query(
        {"type": "ObjectSomeValuesFrom", "property": EX + "teaches", "class": EX + "Course"},
        reasoning="rl",
        answers=["subclasses"],
    )
    assert j["reasoning"]["engine"] == "rl"


def test_el_only_classify_kept_and_dl_query() -> None:
    d = sparkles.Dataset()
    d.update(
        f"""{PREFIXES}
        INSERT DATA {{
          :o a owl:Ontology .
          :A a owl:Class . :B a owl:Class . :C a owl:Class . :D a owl:Class . :BC a owl:Class .
          :r a owl:ObjectProperty .
          :A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :B ] ,
                             [ a owl:Restriction ; owl:onProperty :r ; owl:allValuesFrom :C ] .
          :BC owl:equivalentClass [ a owl:Class ; owl:intersectionOf ( :B :C ) ] .
          [ a owl:Restriction ; owl:onProperty :r ; owl:someValuesFrom :BC ] rdfs:subClassOf :D .
        }}"""
    )
    full = d.ontology.classify(about=EX + "A")
    assert full["reused"] is False
    assert full["tier"] == "horn"
    assert full["complete"] is True
    assert full["classificationSource"]["producer"]["elOnly"] is False
    assert EX + "D" in full["class"]["superClasses"]

    elk = d.ontology.classify(about=EX + "A", el_only=True)
    assert elk["reused"] is False
    assert elk["tier"] == "horn"
    assert elk["complete"] is False
    assert elk["completeForTaken"] is True
    assert elk["excludedCount"] == 1
    assert elk["classificationSource"]["producer"]["elOnly"] is True
    assert EX + "D" not in elk["class"]["superClasses"]

    # Both modes stay cached separately without clobbering each other.
    full2 = d.ontology.classify(about=EX + "A")
    assert full2["reused"] is True and full2["resultId"] == full["resultId"]
    elk2 = d.ontology.classify(about=EX + "A", el_only=True)
    assert elk2["reused"] is True and elk2["resultId"] == elk["resultId"]

    assert d.ontology.kept_classification()["status"] == "unavailable"
    kept_full = d.ontology.kept_classification(assertions=True)
    assert kept_full["status"] == "available"
    assert kept_full["result"]["elOnly"] is False
    assert kept_full["result"]["resultId"] == full["resultId"]

    kept_elk = d.ontology.kept_classification(assertions=True, el_only=True)
    assert kept_elk["status"] == "available"
    assert kept_elk["result"]["elOnly"] is True
    assert kept_elk["result"]["resultId"] == elk["resultId"]

    # DL query reproduces ELK when el_only=True and uses Horn rules when reasoning="el", el_only=False.
    q_horn = d.ontology.dl_query("r some (B and C)", reasoning="el", answers=["subclasses"])
    assert q_horn["reasoning"]["engine"] == "el"
    assert q_horn["reasoning"]["elOnly"] is False
    assert q_horn["subclasses"] == [EX + "A"]

    q_elk = d.ontology.dl_query("r some (B and C)", el_only=True, answers=["subclasses"])
    assert q_elk["reasoning"]["engine"] == "el"
    assert q_elk["reasoning"]["elOnly"] is True
    assert q_elk["reasoning"]["complete"] is False
    assert q_elk["subclasses"] == []

    with pytest.raises(sparkles.InvalidInputError):
        d.ontology.dl_query("r some (B and C)", reasoning="rl", el_only=True)


def test_search_ranks_entities_with_typos() -> None:
    d = sparkles.Dataset()
    d.update(
        f"""{PREFIXES} PREFIX oio: <http://www.geneontology.org/formats/oboInOwl#>
        INSERT DATA {{
          :Glucose a owl:Class ; rdfs:label "glucose"@en , "Glukose"@de .
          :G6P a owl:Class ; rdfs:label "glucose 6-phosphate" .
          :Sugar a owl:Class ; rdfs:label "sugar" ; oio:hasExactSynonym "saccharide" .
          :has a owl:ObjectProperty ; rdfs:label "has glucose part" .
        }}"""
    )
    found = d.ontology.search("glucose")
    assert [r["iri"] for r in found["results"]] == [EX + "Glucose", EX + "G6P", EX + "has"]
    top = found["results"][0]
    assert top["type"] == "entity" and top["kinds"] == ["class"]
    assert top["match"]["kind"] == "exact" and top["match"]["highlight"] == [[0, 7]]
    assert found["more"] is False
    # one typo, the caller's language for the label, and a kind filter
    found = d.ontology.search("glucsoe", kind="class", limit=1)
    assert found["results"][0]["iri"] == EX + "Glucose"
    assert found["results"][0]["match"]["distance"] == 1
    assert found["more"] is True
    assert d.ontology.search("glucose", lang="de")["results"][0]["label"] == "Glukose"
    assert d.ontology.search("saccharide")["results"][0]["match"]["field"] == "synonym"
    assert [r["iri"] for r in d.ontology.search("gluc", kind="property")["results"]] == [EX + "has"]


def test_hierarchy_and_term_read_one_entity() -> None:
    d = sparkles.Dataset()
    d.update(
        f"""{PREFIXES} INSERT DATA {{
          :Animal a owl:Class ; rdfs:label "animal" .
          :Dog a owl:Class ; rdfs:label "dog" ; rdfs:subClassOf :Animal .
          :Tail a owl:Class ; rdfs:subClassOf [ a owl:Restriction ;
            owl:onProperty :partOf ; owl:someValuesFrom :Dog ] .
          :partOf a owl:ObjectProperty .
        }}"""
    )
    roots = d.ontology.hierarchy()
    assert [n["label"] for n in roots["children"]][0] == "animal"
    kids = d.ontology.hierarchy(EX + "Animal")
    assert [n["iri"] for n in kids["children"]] == [EX + "Dog"]
    up = d.ontology.hierarchy(EX + "Dog", ancestors=True)
    assert up["ancestors"]["edges"] == [[EX + "Dog", EX + "Animal"]]
    t = d.ontology.term(EX + "Dog")
    assert t["label"] == "dog" and t["kinds"] == ["class"]
    assert any(a["type"] == "SubClassOf" for a in t["axioms"])
    assert t["mentions"]["total"] == 1
    assert t["names"][EX + "Tail"]["shortForm"]
    with pytest.raises(sparkles.NotFoundError):
        d.ontology.term(EX + "Nothing")


def test_individual_pages_preserve_graph_cursor_and_revision(tmp_path) -> None:
    d = sparkles.Dataset(str(tmp_path / "individual-pages"))
    graph = EX + "individuals"
    d.update(f"""{PREFIXES} INSERT DATA {{ GRAPH <{graph}> {{
      :Person a owl:Class . :loose a owl:NamedIndividual .
      :a a :Person . :b a :Person . :c a :Person .
    }} GRAPH :hidden {{ :hidden a :Person }} }}""")
    roots = d.ontology.individuals(graph, imports=False, limit=1)
    assert roots["groups"] == [{"type": None, "total": 1}]
    assert roots["next"] == ""
    at = roots["commit"]
    types = d.ontology.individuals(graph, imports=False, limit=1, after=roots["next"], at=at)
    assert [g["type"]["iri"] for g in types["groups"]] == [EX + "Person"]
    assert types["next"] is None
    first = d.ontology.individuals(graph, imports=False, type=EX + "Person", limit=2, at=at)
    assert [i["iri"] for i in first["individuals"]] == [EX + "a", EX + "b"]
    assert first["next"] == EX + "b" and first["total"] == 3
    d.update(f"{PREFIXES} INSERT DATA {{ GRAPH <{graph}> {{ :d a :Person }} }}")
    last = d.ontology.individuals(graph, imports=False, type=EX + "Person", limit=2, after=first["next"], at=at)
    assert last["commit"] == at and last["next"] is None
    assert [i["iri"] for i in last["individuals"]] == [EX + "c"]
    located = d.ontology.individuals(graph, imports=False, iri=EX + "c", at=at)
    assert [t["iri"] for t in located["individuals"][0]["types"]] == [EX + "Person"]


def test_fetching_ontology_reads_require_a_live_dataset(ds: sparkles.Dataset) -> None:
    onto = ds.ontology
    for read in (onto.summary, onto.entities, onto.axioms, onto.kept_classification):
        answer = read(imports="fetch")
        assert answer["fetchedImports"] == []
        assert answer["fetchWarnings"] == []
    with pytest.raises((ValueError, sparkles.InvalidInputError)):
        onto.summary(imports="fetch", at=1)

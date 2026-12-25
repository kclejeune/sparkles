"""Datasets: opening, loading, quads, dumps and maintenance (A1–A3, A10, A13)."""

from __future__ import annotations

import gzip
import io
from pathlib import Path

import pytest
from conftest import TURTLE, ex, foaf

import sparkles
from sparkles import (
    BlankNode,
    Dataset,
    DatasetLockedError,
    DefaultGraph,
    InvalidInputError,
    Literal,
    NamedNode,
    Quad,
    RdfFormat,
    RdfSyntaxError,
    Triple,
)


def test_a1_memory_dataset() -> None:
    ds = Dataset()
    assert len(ds) == 0 and ds.path is None
    assert ds.load(b'<a:s> <a:p> "x" .', "nt") == 1
    assert len(ds) == 1
    assert Quad(NamedNode("a:s"), NamedNode("a:p"), Literal("x")) in ds
    assert Triple(NamedNode("a:s"), NamedNode("a:p"), Literal("x")) in ds
    assert Quad(NamedNode("a:s"), NamedNode("a:p"), Literal("y")) not in ds
    assert repr(Dataset.memory()) == "<Dataset in memory>"


def test_a2_compressed_inputs(tmp_path: Path) -> None:
    plain = tmp_path / "data.ttl"
    plain.write_text(TURTLE)
    packed = tmp_path / "data.ttl.gz"
    packed.write_bytes(gzip.compress(TURTLE.encode()))
    a, b, c = Dataset(), Dataset(), Dataset()
    n = a.load(path=plain)
    assert n == 9
    assert b.load(path=packed) == n
    assert c.load(gzip.compress(TURTLE.encode()), "turtle") == n
    assert set(a) == set(b) == set(c)
    # a misleading extension: the magic bytes win
    odd = tmp_path / "odd.ttl"
    odd.write_bytes(gzip.compress(TURTLE.encode()))
    assert Dataset().load(path=odd) == n
    with pytest.raises(sparkles.SparklesError):
        Dataset().load(TURTLE, "turtle", compression="zstd")


def test_load_forms(tmp_path: Path) -> None:
    ds = Dataset()
    assert ds.load(io.BytesIO(TURTLE.encode()), RdfFormat.TURTLE) == 9
    assert ds.load(io.StringIO('<http://ex.org/z> <http://ex.org/p> "z" .'), "text/turtle") == 1
    g = NamedNode("http://ex.org/g")
    assert ds.load('<http://ex.org/z> <http://ex.org/p> "z" .', "nt", to_graph=g) == 1
    assert ds.named_graphs() == [g]
    assert ds.load("<s> <p> <o> .", "ttl", base_iri="http://base.org/") == 1
    assert Quad(NamedNode("http://base.org/s"), NamedNode("http://base.org/p"), NamedNode("http://base.org/o")) in ds
    trig = tmp_path / "data.trig"
    trig.write_text("<http://ex.org/q> { <http://ex.org/a> <http://ex.org/b> 1 . }")
    assert ds.load_files([trig]) == 1
    with pytest.raises(ValueError):
        ds.load("<a> <b> <c> .")  # no format
    with pytest.raises(ValueError):
        ds.load("x", "no-such-format")
    with pytest.raises(FileNotFoundError):
        ds.load(path=tmp_path / "missing.ttl")
    with pytest.raises(RdfSyntaxError) as e:
        ds.load("<a> <b> .", "turtle")
    assert isinstance(e.value, SyntaxError)


def test_a3_persistent_dataset(tmp_path: Path) -> None:
    db = tmp_path / "db"
    with Dataset(db) as ds:
        assert ds.path == str(db)
        ds.load(TURTLE, "turtle")
        n = len(ds)
        with pytest.raises(DatasetLockedError) as e:
            Dataset(db)
        assert isinstance(e.value, OSError)
    assert ds.closed
    with pytest.raises(InvalidInputError):
        len(ds)
    again = Dataset.open(db)
    assert len(again) == n
    again.close()


def test_group_commit_keyword(tmp_path: Path) -> None:
    """Group commit is on by default; ``group_commit=False`` gives every commit its own
    synchronization, and both settings commit durably."""
    for on in (True, False):
        db = tmp_path / f"db-{on}"
        with Dataset(db, group_commit=on) as ds:
            ds.load(TURTLE, "turtle")
            n = len(ds)
        with Dataset.open(db, group_commit=on) as again:
            assert len(again) == n
    with sparkles.Catalog(tmp_path / "catalog", group_commit=False) as cat:
        assert cat.list() == []


def test_quads_for_pattern(ds: Dataset) -> None:
    assert len(list(ds.quads_for_pattern(ex("alice")))) == 4
    names = {q.object for q in ds.quads_for_pattern(None, foaf("name"))}
    assert names == {Literal("Alice"), Literal("Bob"), Literal("Carol", language="en")}
    assert list(ds.quads_for_pattern(None, None, Literal(17))) == [
        Quad(ex("bob"), foaf("age"), Literal(17))
    ]
    assert list(ds.quads_for_pattern(ex("nobody"))) == []
    assert len(list(ds.quads_for_pattern(graph_name=DefaultGraph()))) == len(ds)
    assert list(ds.quads_for_pattern(graph_name=ex("g"))) == []
    with pytest.raises(TypeError):
        ds.quads_for_pattern(None, "http://xmlns.com/foaf/0.1/name")  # type: ignore[arg-type]


def test_quads_for_pattern_reads_every_choice_of_terms(tmp_path: Path) -> None:
    """A dataset in memory looks native terms up where they are, and one on disk converts
    them first. Both answer as a filter over all the quads does."""
    data = """
    <http://ex.org/a> <http://ex.org/p> "x" .
    <http://ex.org/a> <http://ex.org/p> "x"@en .
    <http://ex.org/a> <http://ex.org/q> <http://ex.org/b> <http://ex.org/g> .
    <http://ex.org/b> <http://ex.org/p> "x" <http://ex.org/g> .
    _:n <http://ex.org/p> "1"^^<http://www.w3.org/2001/XMLSchema#integer> .
    _:n <http://ex.org/p> "x" _:n .
    <http://ex.org/b> <http://ex.org/q> <<( <http://ex.org/a> <http://ex.org/p> "x" )>> .
    """
    with Dataset() as memory, Dataset(tmp_path / "db") as disk:
        for ds in (memory, disk):
            ds.load(data, "nq")
            quads = list(ds)
            assert len(quads) == 7
            for probe in quads:
                parts = (probe.subject, probe.predicate, probe.object, probe.graph_name)
                for mask in range(16):
                    s, p, o, g = (t if mask >> i & 1 else None for i, t in enumerate(parts))
                    want = {
                        q
                        for q in quads
                        if (s is None or q.subject == s)
                        and (p is None or q.predicate == p)
                        and (o is None or q.object == o)
                        and (g is None or q.graph_name == g)
                    }
                    got = list(ds.quads_for_pattern(s, p, o, g))  # type: ignore[arg-type]
                    assert len(got) == len(want)
                    assert set(got) == want
            for wrong in ((Literal("x"),), (None, BlankNode("n")), (None, None, None, Literal("x"))):
                with pytest.raises(TypeError):
                    ds.quads_for_pattern(*wrong)  # type: ignore[arg-type]
    with pytest.raises(ValueError, match="closed"):
        memory.quads_for_pattern(ex("a"))


def test_a13_streaming_iteration() -> None:
    ds = Dataset()
    n = 10_000
    ds.extend(Quad(ex(f"s{i}"), ex("p"), Literal(i)) for i in range(n))
    it = ds.quads_for_pattern(None, ex("p"))
    first = next(it)
    ds.add(Quad(ex("late"), ex("p"), Literal(-1)))
    rest = list(it)
    assert len(rest) + 1 == n
    assert first not in rest
    assert Quad(ex("late"), ex("p"), Literal(-1)) not in rest
    assert len(list(ds)) == n + 1


def test_add_remove_extend(ds: Dataset) -> None:
    q = Quad(ex("dave"), foaf("name"), Literal("Dave"), ex("g"))
    assert ds.add(q) is True
    assert ds.add(q) is False
    assert q in ds
    assert ds.remove(q) is True
    assert ds.remove(q) is False
    assert ds.extend([q, Triple(ex("dave"), foaf("age"), Literal(30))]) == 2
    assert ds.named_graphs() == [ex("g")]
    assert ds.clear_graph(ex("g")) == 1
    assert ds.named_graphs() == []
    assert ds.clear_graph(DefaultGraph()) > 0
    assert len(ds) == 0
    ds.load(TURTLE, "turtle")
    ds.clear()
    assert len(ds) == 0


def test_blank_nodes(ds: Dataset) -> None:
    b = BlankNode("x")
    ds.extend([Quad(b, ex("p"), Literal(1)), Quad(b, ex("q"), Literal(2))])
    (q,) = ds.quads_for_pattern(None, ex("p"))
    stored = q.subject
    assert isinstance(stored, BlankNode)
    # the same label within one write names one node; a stored label names it again
    assert len(list(ds.quads_for_pattern(stored))) == 2
    assert ds.remove(Quad(stored, ex("q"), Literal(2)))
    rows = list(ds.query("SELECT ?b WHERE { ?b <http://ex.org/p> 1 }"))
    assert rows[0]["b"] == stored


def test_minted_blank_nodes_are_not_stored_ones(ds: Dataset) -> None:
    ds.extend([Quad(BlankNode("x"), ex("p"), Literal(1))])
    (q,) = ds.quads_for_pattern(None, ex("p"))
    stored = q.subject
    assert isinstance(stored, BlankNode) and stored.value.startswith("b")
    # a blank node that a query mints has a label of its own kind
    (row,) = ds.query("SELECT (BNODE() AS ?n) WHERE {}")
    minted = row["n"]
    assert isinstance(minted, BlankNode) and minted.value.startswith("q")
    # a later request does not take it for a stored node or for one it mints itself
    assert list(ds.quads_for_pattern(minted)) == []
    assert ds.query("ASK { ?n ?p ?o }", bindings={"n": minted}) is False
    same = "ASK { BIND(BNODE() AS ?m) FILTER(sameTerm(?m, ?n)) }"
    assert ds.query(same, bindings={"n": minted}) is False
    assert ds.query("ASK { ?n ?p ?o }", bindings={"n": stored}) is True
    # inserted by an update, it becomes a new stored node
    ds.update("INSERT { ?n <http://ex.org/q> 2 } WHERE { BIND(BNODE() AS ?n) }")
    (made,) = ds.quads_for_pattern(None, ex("q"))
    assert isinstance(made.subject, BlankNode) and made.subject.value.startswith("b")
    assert made.subject != stored


def test_a10_dump(ds: Dataset, tmp_path: Path) -> None:
    ds.add(Quad(ex("a"), ex("p"), Literal("in g"), ex("g")))
    data = ds.dump(format="nq")
    assert isinstance(data, bytes)
    copy = Dataset()
    copy.load(data, "nq")
    assert set(copy) == set(ds)
    # a triple format writes the default graph, or from_graph
    ttl = ds.dump(format=RdfFormat.TURTLE)
    assert ttl is not None and b"in g" not in ttl and b"Alice" in ttl
    g = ds.dump(format="nt", from_graph=ex("g"))
    assert g == b'<http://ex.org/a> <http://ex.org/p> "in g" .\n'
    # a path takes its format and codec from its name
    out = tmp_path / "out.nq.zst"
    assert ds.dump(out) is None
    assert out.read_bytes()[:4] == b"\x28\xb5\x2f\xfd"
    back = Dataset()
    back.load(path=out)
    assert set(back) == set(ds)
    gz = tmp_path / "out.ttl"
    ds.dump(gz, compression="gzip")
    assert gzip.decompress(gz.read_bytes()) == ttl
    buf = io.BytesIO()
    ds.dump(buf, "trig")
    assert b"ex:g {" in buf.getvalue()
    with pytest.raises(InvalidInputError):
        ds.dump()
    with pytest.raises(FileNotFoundError):
        ds.dump(tmp_path / "missing" / "x.nq")


def test_compact_backup_prefixes(tmp_path: Path) -> None:
    ds = Dataset(tmp_path / "db")
    ds.load(TURTLE, "turtle")
    ds.add(Quad(ex("x"), ex("p"), Literal(1)))
    ds.compact()
    assert len(ds) == 10
    path = ds.backup(tmp_path / "backups")
    restored = Dataset()
    restored.load(path=path)
    assert set(restored) == set(ds)
    assert ds.prefixes["ex"] == "http://ex.org/"
    ds.set_prefix("s", "http://schema.org/")
    assert ds.prefixes["s"] == "http://schema.org/"
    ds.close()


def test_union_default_graph() -> None:
    ds = Dataset(union_default_graph=True)
    ds.add(Quad(ex("a"), ex("p"), Literal(1), ex("g")))
    assert ds.ask("ASK { <http://ex.org/a> ?p ?o }")
    assert Dataset().query("ASK { GRAPH ?g { ?s ?p ?o } }") is False


def test_parse_and_serialize(tmp_path: Path) -> None:
    quads = list(sparkles.parse(TURTLE, "turtle"))
    assert len(quads) == 9 and all(q.graph_name == DefaultGraph() for q in quads)
    nt = sparkles.serialize(quads, format="nt")
    assert nt is not None
    assert len(list(sparkles.parse(nt, "nt"))) == 9
    triples = [q.triple for q in quads]
    ttl = sparkles.serialize(triples, format="turtle", prefixes={"ex": "http://ex.org/"})
    assert ttl is not None and b"@prefix ex:" in ttl
    out = tmp_path / "x.nq"
    sparkles.serialize(quads, out)
    assert len(list(sparkles.parse(path=out))) == 9
    with pytest.raises(InvalidInputError):
        sparkles.serialize([Quad(ex("a"), ex("p"), Literal(1), ex("g"))], format="nt")


def test_formats() -> None:
    assert RdfFormat.from_extension("ttl") == RdfFormat.TURTLE
    assert RdfFormat.from_extension(".nq") == RdfFormat.N_QUADS
    assert RdfFormat.from_media_type("application/trig; charset=utf-8") == RdfFormat.TRIG
    assert RdfFormat.from_extension("unknown") is None
    assert RdfFormat.N_QUADS.supports_datasets and not RdfFormat.TURTLE.supports_datasets
    assert RdfFormat.JSON_LD.media_type == "application/ld+json"
    assert repr(RdfFormat.RDF_XML) == "RdfFormat.RDF_XML"


JENA_PATCHES = Path(__file__).resolve().parents[2] / "sparkles-core" / "tests" / "patch"


def test_apply_patch() -> None:
    ds = Dataset()
    s = ds.apply_patch('TX .\nA <urn:a> <urn:p> "1" .\nA <urn:b> <urn:p> <urn:c> <urn:g> .\nTC .\n')
    assert (s.committed, s.commit, s.inserted, s.deleted, s.rows) == (True, 1, 2, 0, 4)
    assert len(ds) == 2
    assert ds.history.commits(1)[0].kind == "patch"
    # TA aborts the whole patch
    s = ds.apply_patch(b"A <urn:q> <urn:p> 1 . TA .")
    assert s.aborted and not s.committed and len(ds) == 2
    # prefix rows change the prefixes without a commit
    s = ds.apply_patch('PA "ex" <http://example.org/> .', message="unused")
    assert s.prefixes_set == 1 and not s.committed
    assert ds.prefixes["ex"] == "http://example.org/"
    # the binary form, as Jena writes it
    s = ds.apply_patch((JENA_PATCHES / "jena-1.trp").read_bytes(), binary=True)
    assert (s.inserted, s.deleted) == (10, 1)
    with pytest.raises(RdfSyntaxError):
        ds.apply_patch("A <urn:a> <urn:p> .")
    with pytest.raises(InvalidInputError):
        ds.apply_patch('A "s" <urn:p> 1 .')
    with pytest.raises(TypeError):
        ds.apply_patch(42)  # type: ignore[arg-type]


def test_contains_checks_the_type_before_the_dataset_state():
    ds = Dataset()
    ds.close()
    with pytest.raises(TypeError):
        object() in ds


def _probes(ds):
    """Quads that are there and quads that are not, with a triple and repeats."""
    stored = list(ds)
    unknown = NamedNode("urn:unknown")
    probes = []
    for q in stored:
        probes.append(q)
        probes.append(Quad(unknown, q.predicate, q.object, q.graph_name))
        probes.append(Quad(q.subject, unknown, q.object, q.graph_name))
        probes.append(Quad(q.subject, q.predicate, unknown, q.graph_name))
        probes.append(Quad(q.subject, q.predicate, q.object, unknown))
        probes.append(Triple(q.subject, q.predicate, q.object))
        probes.append(q)
    return probes


@pytest.mark.parametrize("on_disk", [False, True])
@pytest.mark.parametrize("copies", [1, 40])
def test_contains_all_answers_each_quad_as_in_does(tmp_path, on_disk, copies):
    """A short batch in memory is answered with the GIL held and a longer one, or one
    on disk, without it, and each answers as `in` does."""
    ds = Dataset(str(tmp_path / "db")) if on_disk else Dataset()
    ds.load(
        b"""<urn:a> <urn:p> <urn:b> .
<urn:a> <urn:p> "1"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> .
<urn:a> <urn:p> "chat"@fr <urn:g> .
_:x <urn:q> <<( <urn:a> <urn:p> <urn:b> )>> <urn:g> .
""",
        format="nq",
    )
    probes = _probes(ds) * copies
    assert len(probes) == 28 * copies
    answers = ds.contains_all(probes)
    assert answers == [p in ds for p in probes]
    assert sum(answers) == (4 * 2 + 1) * copies
    # any iterable is read, and an empty one gives an empty answer
    assert ds.contains_all(iter(probes)) == answers
    assert ds.contains_all([]) == []
    assert all(type(a) is bool for a in answers)


def test_contains_all_refuses_what_is_not_a_quad_and_a_closed_dataset():
    ds = Dataset()
    q = Quad(NamedNode("a:s"), NamedNode("a:p"), Literal("x"))
    ds.add(q)
    with pytest.raises(TypeError):
        ds.contains_all([q, object()])
    with pytest.raises(TypeError):
        ds.contains_all(42)  # type: ignore[arg-type]
    ds.close()
    # the type is checked before the dataset's state, as `in` checks it
    with pytest.raises(TypeError):
        ds.contains_all([object()])
    with pytest.raises(InvalidInputError, match="closed"):
        ds.contains_all([q])

"""The Arrow export of SELECT results: the type each column gets, what stays a term, and
reads by pyarrow, DuckDB and Polars. Each library is optional."""

from __future__ import annotations

import datetime as dt
import gc
import math
from decimal import Decimal
from typing import Any

import pytest
from conftest import EX, ex

from sparkles import (
    BudgetExceededError,
    CancelledError,
    CancelToken,
    Dataset,
    InvalidInputError,
    Literal,
    Quad,
    Triple,
)

pa = pytest.importorskip("pyarrow")

XSD = "http://www.w3.org/2001/XMLSchema#"
IRI = pa.dictionary(pa.int32(), pa.string())


def table(rows: Any) -> Any:
    out = pa.RecordBatchReader.from_stream(rows).read_all()
    out.validate(full=True)
    return out


def values(*cells: str, encoding: str = "typed") -> Any:
    """One column `v` of the given SPARQL terms, in order."""
    query = f"PREFIX xsd: <{XSD}> SELECT ?v {{ VALUES ?v {{ {' '.join(cells)} }} }}"
    return table(Dataset().select(query).arrow(encoding))


def metadata(out: Any, name: str = "v") -> dict[str, str]:
    found = out.schema.field(name).metadata or {}
    return {k.decode(): v.decode() for k, v in found.items()}


@pytest.mark.parametrize(
    ("datatype", "cells", "arrow", "expected"),
    [
        ("integer", ["1", "-20"], pa.int64(), [1, -20]),
        # past the 60 bits of an inline id
        ("integer", ["1", str(2**63 - 1)], pa.int64(), [1, 2**63 - 1]),
        ("int", ["7"], pa.int64(), [7]),
        ("unsignedByte", ["255"], pa.int64(), [255]),
        ("double", ["0.5", "0.1"], pa.float64(), [0.5, 0.1]),
        ("float", ["0.5"], pa.float32(), [0.5]),
        ("decimal", ["1.25", "-3"], pa.decimal128(38, 18), [Decimal("1.25"), Decimal(-3)]),
        ("boolean", ["true", "false"], pa.bool_(), [True, False]),
        ("string", ["a", "", "é\U0001f310"], pa.string(), ["a", "", "é\U0001f310"]),
        (
            "date",
            ["2024-02-29", "1969-12-31"],
            pa.date32(),
            [dt.date(2024, 2, 29), dt.date(1969, 12, 31)],
        ),
        (
            "dateTime",
            ["2024-02-29T12:34:56.789", "2024-02-29T00:00:00.000001"],
            pa.timestamp("us"),
            [
                dt.datetime(2024, 2, 29, 12, 34, 56, 789000),
                dt.datetime(2024, 2, 29, 0, 0, 0, 1),
            ],
        ),
        (
            "dateTime",
            ["2024-02-29T12:00:00Z"],
            pa.timestamp("us", tz="UTC"),
            [dt.datetime(2024, 2, 29, 12, tzinfo=dt.timezone.utc)],
        ),
        (
            "dateTime",
            ["2024-02-29T12:00:00-05:30"],
            pa.timestamp("us", tz="-05:30"),
            [dt.datetime(2024, 2, 29, 17, 30, tzinfo=dt.timezone.utc)],
        ),
    ],
)
def test_homogeneous_literals_are_native(
    datatype: str, cells: list[str], arrow: Any, expected: list[Any]
) -> None:
    out = values(*(f'"{c}"^^xsd:{datatype}' for c in cells), "UNDEF")
    assert out.schema.field("v").type == arrow
    assert out["v"].to_pylist() == [*expected, None]
    assert out["v"].null_count == 1
    assert metadata(out) == {
        "sparkles.term": "literal",
        "sparkles.datatype": XSD + datatype,
        "sparkles.lexical": "canonical",
    }


def test_special_doubles() -> None:
    got = values(*(f'"{c}"^^xsd:double' for c in ["NaN", "INF", "-INF", "-0"]))["v"].to_pylist()
    assert math.isnan(got[0])
    assert got[1:3] == [math.inf, -math.inf]
    assert math.copysign(1, got[3]) == -1


def test_normalized_lexical_forms_are_reported() -> None:
    for cells, expected in [
        (['"01"^^xsd:integer', '"1"^^xsd:integer'], [1, 1]),
        (['"1.0"^^xsd:decimal'], [Decimal(1)]),
        (['"1.5e3"^^xsd:double'], [1500.0]),
        (['"1"^^xsd:boolean'], [True]),
    ]:
        out = values(*cells)
        assert out["v"].to_pylist() == expected
        assert metadata(out)["sparkles.lexical"] == "normalized"
        # the other encoding still has them as written
        text = values(*cells, encoding="ntriples")["v"].to_pylist()
        assert text == [c.replace("xsd:", f"<{XSD}") + ">" for c in cells]


@pytest.mark.parametrize(
    "cells",
    [
        # datatypes, kinds or time zones that differ
        ["1", "1.5"],
        ["1", '"1"^^xsd:int'],
        ["1", '"one"'],
        [f"<{EX}a>", '"a"'],
        ['"2024-01-01T00:00:00Z"^^xsd:dateTime', '"2024-01-01T00:00:00"^^xsd:dateTime'],
        ['"2024-01-01T00:00:00Z"^^xsd:dateTime', '"2024-01-01T00:00:00+01:00"^^xsd:dateTime'],
        # no exact native value
        ['"9223372036854775808"^^xsd:integer'],
        ['"0.1234567890123456789"^^xsd:decimal'],
        ['"2024-01-01T00:00:00.0000001"^^xsd:dateTime'],
        ['"2024-01-01Z"^^xsd:date'],
        ['"four"^^xsd:integer', "4"],
        ['"300"^^xsd:byte'],
        # no native type
        ['"a"@en', '"a"@en'],
        ['"a"@en', '"a"'],
        ['"2024"^^xsd:gYear'],
        [f'"x"^^<{EX}type>'],
        [f"<<( <{EX}s> <{EX}p> 1 )>>"],
    ],
)
def test_other_columns_keep_whole_terms(cells: list[str]) -> None:
    out = values(*cells, "UNDEF", cells[0])
    assert out.schema.field("v").type == IRI
    assert metadata(out) == {"sparkles.term": "term"}
    text = values(*cells, "UNDEF", cells[0], encoding="ntriples")
    assert out["v"].to_pylist() == text["v"].to_pylist()
    query = f"PREFIX xsd: <{XSD}> SELECT ?v {{ VALUES ?v {{ {' '.join(cells)} }} }}"
    found = [row["v"] for row in Dataset().select(query)]
    terms = [f"<<( {t} )>>" if isinstance(t, Triple) else str(t) for t in found]
    assert out["v"].to_pylist() == [*terms, None, terms[0]]


def test_iris_blank_nodes_and_unbound_columns() -> None:
    ds = Dataset()
    ds.load(f"<{EX}a> <{EX}p> _:x . <{EX}b> <{EX}p> _:x .", "turtle")
    query = "SELECT ?s ?p ?o ?none { ?s ?p ?o } ORDER BY ?s"
    out = table(ds.select(query))
    assert out.schema.types == [IRI, IRI, IRI, pa.null()]
    assert out["s"].to_pylist() == [EX + "a", EX + "b"]
    assert metadata(out, "s") == {"sparkles.term": "iri"}
    # one dictionary entry for a repeated term
    assert out["p"].chunk(0).dictionary.to_pylist() == [EX + "p"]
    blank = str(next(ds.select(query))["o"])
    assert out["o"].to_pylist() == [blank, blank]
    assert blank.startswith("_:")
    assert metadata(out, "o") == {"sparkles.term": "term"}
    assert out["none"].null_count == 2
    assert metadata(out, "none") == {"sparkles.term": "unbound"}


def test_no_rows() -> None:
    out = table(Dataset().select("SELECT ?s { ?s ?p ?o }"))
    assert out.num_rows == 0
    assert out.schema.types == [pa.null()]


def test_the_type_covers_every_batch_but_no_consumed_row() -> None:
    query = "SELECT ?s ?o { ?s ?p ?o } ORDER BY ?s"
    ds = Dataset()
    ds.extend(Quad(ex(f"s{i:05}"), ex("p"), Literal(i)) for i in range(3000))
    out = table(ds.select(query))
    assert out["o"].to_pylist() == list(range(3000))
    assert out["s"].to_pylist() == [f"{EX}s{i:05}" for i in range(3000)]
    # one string in the last batch makes the whole column terms
    ds.add(Quad(ex("s99999"), ex("p"), Literal("last")))
    out = table(ds.select(query))
    assert out.schema.field("o").type == IRI
    assert out["o"].to_pylist()[-2:] == [f'"2999"^^<{XSD}integer>', '"last"']
    # a string in a row already read does not
    ds.add(Quad(ex("s"), ex("p"), Literal("first")))
    ds.remove(Quad(ex("s99999"), ex("p"), Literal("last")))
    rows = ds.select(query)
    assert next(rows)["o"] == Literal("first")
    assert next(rows)["o"] == Literal(0)
    out = table(rows)
    assert out["o"].to_pylist() == list(range(1, 3000))
    assert list(rows) == []


def test_arrow_is_lazy_and_consumes_once() -> None:
    rows = Dataset().select("SELECT ?v { VALUES ?v { 1 2 } }")
    with pytest.raises(ValueError, match="unknown Arrow encoding"):
        rows.arrow("csv")  # type: ignore[arg-type]
    export = rows.arrow()
    assert next(rows)["v"] == Literal(1)
    assert table(export)["v"].to_pylist() == [2]
    with pytest.raises(InvalidInputError):
        table(export)


def test_a_refused_schema_pass_keeps_the_solutions() -> None:
    ds = Dataset()
    ds.extend(Quad(ex(f"s{i}"), ex("p"), Literal("x" * 200_000 + str(i))) for i in range(20))
    query = "SELECT ?o { ?s ?p ?o }"
    rows = ds.select(query, max_memory_bytes=1 << 20)
    with pytest.raises(BudgetExceededError):
        pa.RecordBatchReader.from_stream(rows)
    token = CancelToken()
    rows = ds.select(query, cancel=token)
    token.cancel()
    for _ in range(2):  # not "already consumed"
        with pytest.raises(CancelledError):
            pa.RecordBatchReader.from_stream(rows)


def test_repeated_terms_share_one_charged_copy() -> None:
    ds = Dataset()
    literal = Literal("x" * (256 << 10), language="en")
    ds.extend(Quad(ex(f"s{i}"), ex("p"), literal) for i in range(3))
    binds = " ".join(f"BIND(?o AS ?v{i})" for i in range(2))
    rows = ds.select(f"SELECT ?v0 ?v1 {{ ?s ?p ?o {binds} }}")
    reader = pa.RecordBatchReader.from_stream(rows)
    batch = reader.read_next_batch()
    reader.close()
    del reader, rows, ds
    gc.collect()
    assert batch.num_rows == 3
    column = batch.column(1)
    assert len(column.dictionary) == 1
    assert column[1].as_py() == str(literal)


def test_buffers_are_aligned() -> None:
    out = values("1.5", "2.5", "UNDEF")
    buffers = [b for b in out["v"].chunk(0).buffers() if b is not None]
    assert all(b.address % 64 == 0 for b in buffers)


def test_ipc_and_parquet_round_trip(tmp_path: Any) -> None:
    ds = people()
    out = table(ds.select(PEOPLE))
    sink = pa.BufferOutputStream()
    with pa.ipc.new_stream(sink, out.schema) as writer:
        writer.write_table(out)
    back = pa.ipc.open_stream(sink.getvalue()).read_all()
    assert back.equals(out)
    assert back.schema.equals(out.schema, check_metadata=True)
    parquet = pytest.importorskip("pyarrow.parquet")
    parquet.write_table(out, tmp_path / "people.parquet")
    assert parquet.read_table(tmp_path / "people.parquet").to_pylist() == out.to_pylist()


# ------------------------------------------------------------------- libraries ----

PEOPLE = f"""PREFIX ex: <{EX}>
SELECT ?s ?class ?age ?price ?born ?at ?label ?mixed ?none {{
  ?s a ?class ; ex:age ?age ; ex:price ?price ; ex:born ?born ; ex:at ?at ; ex:mixed ?mixed .
  OPTIONAL {{ ?s ex:label ?label }}
}} ORDER BY ?age"""


def people(rows: int = 2500) -> Dataset:
    """Enough rows for several batches, whose dictionaries differ."""
    ds = Dataset()
    lines = [f"@prefix ex: <{EX}> . @prefix xsd: <{XSD}> ."]
    for i in range(rows):
        label = f'; ex:label "n{i}"' if i % 2 == 0 else ""
        mixed = [str(i), f'"m{i}"@en', f"ex:m{i}"][i % 3]
        lines.append(
            f"ex:s{i} a ex:C{i // 1000} ; ex:age {i} ; ex:price {i}.25 ; "
            f'ex:born "2000-01-02"^^xsd:date ; ex:at "2024-01-02T03:04:05Z"^^xsd:dateTime ; '
            f"ex:mixed {mixed} {label} ."
        )
    ds.load("\n".join(lines), "turtle")
    return ds


def check_people(rows: list[tuple[Any, ...]], count: int = 2500) -> None:
    assert len(rows) == count
    for i in (0, 1, 2, 1023, 1024, count - 1):
        s, cls, age, price, born, at, label, mixed, none = rows[i]
        assert (s, cls, age) == (f"{EX}s{i}", f"{EX}C{i // 1000}", i)
        assert price == Decimal(i) + Decimal("0.25")
        assert born == dt.date(2000, 1, 2)
        assert at == dt.datetime(2024, 1, 2, 3, 4, 5, tzinfo=dt.timezone.utc)
        assert label == (f"n{i}" if i % 2 == 0 else None)
        assert mixed == [f'"{i}"^^<{XSD}integer>', f'"m{i}"@en', f"<{EX}m{i}>"][i % 3]
        assert none is None


def test_pyarrow_reads_every_type() -> None:
    out = table(people().select(PEOPLE))
    check_people([tuple(row.values()) for row in out.to_pylist()])


def test_duckdb_reads_a_reader() -> None:
    duckdb = pytest.importorskip("duckdb")
    con = duckdb.connect()
    con.execute("SET TimeZone = 'UTC'")
    reader = pa.RecordBatchReader.from_stream(people().select(PEOPLE))
    con.register("people", reader)
    con.execute("CREATE TABLE kept AS SELECT * FROM people")
    kinds = [row[1] for row in con.execute("DESCRIBE kept").fetchall()]
    assert kinds[2:7] == ["BIGINT", "DECIMAL(38,18)", "DATE", "TIMESTAMP WITH TIME ZONE", "VARCHAR"]
    epoch = 'SELECT * REPLACE (epoch_us("at") AS "at") FROM kept ORDER BY age'
    rows = [
        (*r[:5], dt.datetime.fromtimestamp(r[5] / 1e6, dt.timezone.utc), *r[6:])
        for r in con.execute(epoch).fetchall()
    ]
    check_people(rows)
    grouped = con.execute(
        'SELECT class::VARCHAR, count(*), sum(age) FROM kept GROUP BY class ORDER BY 1'
    ).fetchall()
    assert grouped == [
        (EX + "C0", 1000, sum(range(1000))),
        (EX + "C1", 1000, sum(range(1000, 2000))),
        (EX + "C2", 500, sum(range(2000, 2500))),
    ]


def test_polars_reads_the_solutions() -> None:
    pl = pytest.importorskip("polars")
    frame = pl.DataFrame(people().select(PEOPLE))
    assert frame.schema["age"] == pl.Int64
    assert frame.schema["price"] == pl.Decimal(38, 18)
    assert frame.schema["born"] == pl.Date
    assert frame.schema["at"] == pl.Datetime("us", "UTC")
    assert frame.schema["label"] == pl.String
    assert frame.schema["s"] == pl.Categorical
    check_people(frame.rows())
    # and back through Arrow
    again = pl.from_arrow(frame.to_arrow())
    assert again.rows() == frame.rows()

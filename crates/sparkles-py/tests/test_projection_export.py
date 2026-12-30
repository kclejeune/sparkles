"""Export of graph projections as Arrow tables: directions, weights and names, reads by
pyarrow, DuckDB and Parquet, and the lifetime of the export. pyarrow and DuckDB are
optional."""

from __future__ import annotations

import asyncio
import errno
import gc
import importlib
import json
import os
import stat
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import pytest

from sparkles import (
    BudgetExceededError,
    CancelledError,
    CancelToken,
    ConflictError,
    Dataset,
    InvalidInputError,
    aio,
)
from sparkles.projections import register_duckdb, write_parquet

DATA = """
PREFIX : <urn:>
:a :p :b , :c .
:b :p :c .
:c :q :a .
_:x :p :a .
GRAPH :g { :d :p :e }
"""
LINKS = {"predicates": ["urn:p"]}


@pytest.fixture
def graph() -> Dataset:
    ds = Dataset()
    ds.load(DATA, "trig")
    return ds


def tables(export: Any) -> tuple[Any, Any]:
    pa = pytest.importorskip("pyarrow")
    out = [pa.RecordBatchReader.from_stream(t).read_all() for t in (export.nodes, export.edges)]
    for table in out:
        table.validate(full=True)
    return out[0], out[1]


def named(nodes: Any, edges: Any) -> list[tuple[str, str]]:
    """The edges with the names of their nodes, and blank nodes as `_`."""
    assert nodes["index"].to_pylist() == list(range(len(nodes)))
    names = ["_" if n.startswith("_:") else n for n in nodes["node"].to_pylist()]
    pairs = zip(edges["src"].to_pylist(), edges["dst"].to_pylist())
    return sorted((names[s], names[d]) for s, d in pairs)


def test_info_needs_no_arrow(graph: Dataset) -> None:
    with graph.algorithms.export_projection(LINKS) as export:
        info = export.info
    assert info["commit"] == graph.head_commit.seq
    assert (info["nodes"], info["edges"]) == (4, 4)
    assert info["direction"] == "forward"
    assert (info["symmetric"], info["weighted"], info["aggregate"]) == (False, False, "none")
    assert info["definition"]["predicates"] == [{"iri": "urn:p"}]


def test_directions_and_metadata(graph: Dataset) -> None:
    pa = pytest.importorskip("pyarrow")
    forward = [("_", "urn:a"), ("urn:a", "urn:b"), ("urn:a", "urn:c"), ("urn:b", "urn:c")]
    backward = sorted((d, s) for s, d in forward)
    for direction, expected in [
        ("forward", forward),
        ("backward", backward),
        ("undirected", sorted(forward + backward)),
    ]:
        export = graph.algorithms.export_projection({**LINKS, "direction": direction})
        nodes, edges = tables(export)
        assert named(nodes, edges) == expected
        assert nodes.schema.types == [pa.uint32(), pa.string()]
        assert edges.schema.types == [pa.uint32(), pa.uint32()]
        metadata = {k.decode(): v.decode() for k, v in edges.schema.metadata.items()}
        assert metadata["sparkles.table"] == "edges"
        assert metadata["sparkles.direction"] == direction
        assert int(metadata["sparkles.commit"]) == export.info["commit"]
        ids = {t.schema.metadata[b"sparkles.export"].decode() for t in (nodes, edges)}
        assert ids == {export.info["export"]}
        assert json.loads(metadata["sparkles.definition"]) == export.info["definition"]
    # without a definition every predicate but rdf:type is an edge
    assert graph.algorithms.export_projection().info["edges"] == 5
    assert named(*tables(graph.algorithms.export_projection(LINKS, graph="urn:g"))) == [
        ("urn:d", "urn:e")
    ]


def test_counts_become_weights() -> None:
    pa = pytest.importorskip("pyarrow")
    ds = Dataset()
    ds.load("<urn:a> <urn:p> <urn:b> . <urn:a> <urn:q> <urn:b> . <urn:b> <urn:p> <urn:a> .", "nt")
    both = {"predicates": ["urn:p", "urn:q"]}
    plain = ds.algorithms.export_projection(both)
    assert (plain.info["edges"], plain.info["weighted"]) == (3, False)
    _, edges = tables(ds.algorithms.export_projection({**both, "aggregate": "count"}))
    assert edges.schema.field("weight").type == pa.float32()
    assert sorted(edges["weight"].to_pylist()) == [1.0, 2.0]
    # the maximum of edges without weights is no weight
    largest = ds.algorithms.export_projection({**both, "aggregate": "max"})
    assert (largest.info["edges"], largest.info["weighted"]) == (2, False)
    assert tables(largest)[1].column_names == ["src", "dst"]


def test_named_projection_at_a_past_commit(graph: Dataset) -> None:
    graph.algorithms.projections.put("links", LINKS)
    at = graph.head_commit.seq
    current = graph.algorithms.export_projection("links")
    graph.update("INSERT DATA { <urn:c> <urn:p> <urn:z> }")
    assert current.info["projection"] == "links"
    assert (current.info["commit"], current.info["edges"]) == (at, 4)
    assert graph.algorithms.export_projection("links").info["edges"] == 5
    past = graph.algorithms.export_projection("links", at=at)
    assert (past.info["commit"], past.info["edges"]) == (at, 4)
    with graph.transaction():
        with pytest.raises(ConflictError):
            graph.algorithms.export_projection("links", at=at)


def test_a_past_commit_counts_against_the_memory(tmp_path: Any) -> None:
    ds = Dataset(tmp_path / "db")
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:b> }")
    # Replay must exceed 2 MiB but fit the 35 MiB history cache on hosts where
    # Sparkles cannot detect RAM, even with a larger per-query budget.
    noise = " . ".join(f'<urn:s{i}> <urn:noise> "{i:0100}"' for i in range(8_000))
    ds.update(f"INSERT DATA {{ {noise} }}")
    past = ds.head_commit.seq
    ds.update("INSERT DATA { <urn:b> <urn:p> <urn:c> }")
    limit = 2 << 20
    with pytest.raises(BudgetExceededError):
        ds.algorithms.export_projection(LINKS, at=past, max_memory_bytes=limit)
    assert ds.algorithms.export_projection(LINKS, max_memory_bytes=limit).info["edges"] == 2
    export = ds.algorithms.export_projection(LINKS, at=past, max_memory_bytes=32 << 20, timeout=60)
    assert export.info["edges"] == 1
    export.close()
    ds.close()


def test_refusals(graph: Dataset) -> None:
    with pytest.raises(InvalidInputError, match="no named projection"):
        graph.algorithms.export_projection("missing")
    with pytest.raises(ValueError, match="invalid request"):
        graph.algorithms.export_projection({"edges": ["urn:p"]})
    token = CancelToken()
    token.cancel()
    with pytest.raises(CancelledError):
        graph.algorithms.export_projection(LINKS, cancel=token)
    with pytest.raises(BudgetExceededError):
        graph.algorithms.export_projection(LINKS, max_memory_bytes=1)


def test_a_token_stops_a_reader(graph: Dataset) -> None:
    pa = pytest.importorskip("pyarrow")
    token = CancelToken()
    export = graph.algorithms.export_projection(LINKS, cancel=token)
    reader = pa.RecordBatchReader.from_stream(export.nodes)
    token.cancel()
    with pytest.raises(Exception, match="(?i)cancel"):
        reader.read_all()


def test_batches_outlive_the_export(graph: Dataset) -> None:
    pa = pytest.importorskip("pyarrow")
    export = graph.algorithms.export_projection(LINKS)
    kept, _ = tables(export)
    names = kept["node"].to_pylist()
    late = pa.RecordBatchReader.from_stream(export.nodes)
    table = export.nodes
    export.close()
    export.close()
    with pytest.raises(Exception, match="closed"):
        late.read_all()
    with pytest.raises(InvalidInputError, match="closed"):
        pa.RecordBatchReader.from_stream(table)
    del export, late, table
    graph.close()
    gc.collect()
    assert kept["node"].to_pylist() == names


def test_many_batches() -> None:
    pa = pytest.importorskip("pyarrow")
    count = 70_000
    ds = Dataset()
    ds.load("".join(f"<urn:hub> <urn:p> <urn:leaf:{i}> .\n" for i in range(count)), "nt")
    export = ds.algorithms.export_projection(LINKS)
    batches = list(pa.RecordBatchReader.from_stream(export.edges))
    assert len(batches) == 2
    nodes, edges = tables(export)
    assert len(nodes) == count + 1
    assert named(nodes, edges) == sorted(("urn:hub", f"urn:leaf:{i}") for i in range(count))


def test_duckdb_joins_the_tables(graph: Dataset) -> None:
    pytest.importorskip("pyarrow")
    duckdb = pytest.importorskip("duckdb")
    con = duckdb.connect()
    with graph.algorithms.export_projection(LINKS) as export:
        for nodes, edges in [("t", "t"), ("People", "people"), ("nodes", "NODES")]:
            with pytest.raises(ValueError, match="different names"):
                register_duckdb(con, export, nodes=nodes, edges=edges)
        # neither view of a refused call is registered
        views = "SELECT count(*) FROM duckdb_views() WHERE NOT internal"
        assert con.execute(views).fetchall() == [(0,)]
        register_duckdb(con, export, nodes="people", edges="knows")
        query = """SELECT s.node, d.node FROM knows
            JOIN people s ON s.index = src JOIN people d ON d.index = dst
            WHERE NOT starts_with(s.node, '_:') ORDER BY ALL"""
        # a view is read again by each query
        for _ in range(2):
            assert con.execute(query).fetchall() == [
                ("urn:a", "urn:b"),
                ("urn:a", "urn:c"),
                ("urn:b", "urn:c"),
            ]


def test_parquet_files(graph: Dataset, tmp_path: Any) -> None:
    pytest.importorskip("pyarrow")
    parquet = pytest.importorskip("pyarrow.parquet")
    target = tmp_path / "out"
    export = graph.algorithms.export_projection(LINKS)
    paths = write_parquet(export, target, compression="zstd")
    assert paths == (target / "nodes.parquet", target / "edges.parquet")
    assert sorted(p.name for p in target.iterdir()) == ["edges.parquet", "nodes.parquet"]
    nodes, edges = (parquet.read_table(p) for p in paths)
    assert named(nodes, edges) == named(*tables(export))
    assert nodes.schema.metadata[b"sparkles.table"] == b"nodes"
    # a failed export keeps the files and leaves no others
    before = [p.read_bytes() for p in paths]
    export.close()
    with pytest.raises(InvalidInputError):
        write_parquet(export, target)
    assert [p.read_bytes() for p in paths] == before
    assert len(list(target.iterdir())) == 2


def test_parquet_files_are_replaced_together(
    graph: Dataset, tmp_path: Any, monkeypatch: pytest.MonkeyPatch
) -> None:
    pytest.importorskip("pyarrow")
    parquet = pytest.importorskip("pyarrow.parquet")
    names = ["edges.parquet", "nodes.parquet"]
    # names that a fixed temporary file would take
    for name in names:
        (tmp_path / f"{name}.tmp").write_text("mine")
        (tmp_path / f".{name}.{os.getpid()}.tmp").write_text("mine")

    def contents() -> dict[str, bytes]:
        return {p.name: p.read_bytes() for p in tmp_path.iterdir() if p.is_file()}

    others = contents()
    replace = Path.replace

    def failing(self: Path, target: Any) -> Path:
        if self.suffix == ".tmp" and Path(target).name == "edges.parquet":
            raise OSError("no edges")
        return replace(self, target)

    export = graph.algorithms.export_projection(LINKS)
    larger = graph.algorithms.export_projection()
    with monkeypatch.context() as patch:
        # the nodes are in place when the edges fail
        patch.setattr(Path, "replace", failing)
        with pytest.raises(OSError, match="no edges"):
            write_parquet(export, tmp_path)
    assert contents() == others
    write_parquet(export, tmp_path)
    before = contents()
    assert set(before) == {*others, *names}
    with monkeypatch.context() as patch:
        patch.setattr(Path, "replace", failing)
        with pytest.raises(OSError, match="no edges"):
            write_parquet(larger, tmp_path)
    assert contents() == before

    # nor are they replaced when the directory cannot be locked or synced
    if os.name != "nt":
        fcntl = importlib.import_module("fcntl")
        fsync = os.fsync

        def unlocked(*_: Any) -> None:
            raise OSError(errno.ENOLCK, "no locks")

        def unsynced(file: int) -> None:
            if stat.S_ISDIR(os.fstat(file).st_mode):
                raise OSError(errno.EIO, "no sync")
            fsync(file)

        def stuck(self: Path, target: Any) -> Path:
            if self.suffix == ".old" and self.name.startswith(kept):
                raise OSError(errno.EACCES, "stuck")
            return replace(self, target)

        with monkeypatch.context() as patch:
            patch.setattr(fcntl, "flock", unlocked)
            with pytest.raises(OSError, match="cannot be locked"):
                write_parquet(larger, tmp_path)
        assert contents() == before
        with monkeypatch.context() as patch:
            patch.setattr(os, "fsync", unsynced)
            with pytest.raises(OSError, match="no sync"):
                write_parquet(larger, tmp_path)
        assert contents() == before
        # every file is put back that can be, and the others are kept and named
        for kept in [(".edges",), (".nodes",), (".edges", ".nodes")]:
            with monkeypatch.context() as patch:
                patch.setattr(os, "fsync", unsynced)
                patch.setattr(Path, "replace", stuck)
                with pytest.raises(OSError, match="no sync") as raised:
                    write_parquet(larger, tmp_path)
            backups = sorted(p for p in tmp_path.iterdir() if p.suffix == ".old")
            assert len(backups) == len(kept)
            for backup in backups:
                name = next(n for n in names if backup.name.startswith(f".{n}."))
                assert str(backup) in str(raised.value)
                assert backup.read_bytes() == before[name]
                assert (tmp_path / name).read_bytes() != before[name]
                backup.replace(tmp_path / name)
            assert contents() == before

    # calls at the same time do not mix their files
    exports = [graph.algorithms.export_projection(LINKS) for _ in range(4)]
    with ThreadPoolExecutor(len(exports)) as pool:
        for _ in range(5):
            list(pool.map(lambda e: write_parquet(e, tmp_path), exports))
            ids = {
                parquet.read_schema(tmp_path / name).metadata[b"sparkles.export"] for name in names
            }
            assert len(ids) == 1
    after = contents()
    assert set(after) == {*others, *names}
    assert {name: after[name] for name in others} == others

    (tmp_path / "edges.parquet").unlink()
    (tmp_path / "edges.parquet").mkdir()
    with pytest.raises(FileExistsError, match="not a regular file"):
        write_parquet(export, tmp_path)


def test_async_export() -> None:
    async def run() -> None:
        async with aio.Dataset() as ds:
            await ds.load(DATA, "trig")
            with await ds.algorithms.export_projection(LINKS, timeout=60) as export:
                assert export.info["edges"] == 4
            token = CancelToken()
            token.cancel()
            with pytest.raises(CancelledError):
                await ds.algorithms.export_projection(LINKS, cancel=token)

    asyncio.run(run())

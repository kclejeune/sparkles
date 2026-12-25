"""Helpers that hand an exported graph projection to other tools.

`Dataset.algorithms.export_projection` gives the tables, which any library that reads the
Arrow PyCapsule interface opens by itself. These helpers name them in a DuckDB connection
and write them to Parquet files. DuckDB and pyarrow are not dependencies of this package:
DuckDB is the caller's own connection, and pyarrow is imported when a table is read.
"""

from __future__ import annotations

import os
from importlib import import_module
from pathlib import Path
from typing import Any

from ._sparkles import ProjectionExport

__all__ = ["register_duckdb", "write_parquet"]


def register_duckdb(
    connection: Any, export: ProjectionExport, *, nodes: str = "nodes", edges: str = "edges"
) -> None:
    """Register the two tables of `export` as the views `nodes` and `edges` of a DuckDB
    connection. Each query that names a view reads it from the export again, so the export
    stays open for as long as the views are used."""
    if nodes == edges:
        raise ValueError("the nodes and the edges need different names")
    connection.register(nodes, export.nodes)
    connection.register(edges, export.edges)


def write_parquet(
    export: ProjectionExport, directory: str | os.PathLike[str], **options: Any
) -> tuple[Path, Path]:
    """Write `nodes.parquet` and `edges.parquet` to `directory`, one record batch at a
    time, and return their paths. `options` are those of `pyarrow.parquet.ParquetWriter`.
    The metadata of each schema, with the commit and the definition, is kept in its file.
    Files of the same names are replaced only after both tables have been written."""
    pa = import_module("pyarrow")
    parquet = import_module("pyarrow.parquet")
    target = Path(directory)
    target.mkdir(parents=True, exist_ok=True)
    written: list[tuple[Path, Path]] = []
    try:
        for name, table in (("nodes", export.nodes), ("edges", export.edges)):
            path = target / f"{name}.parquet"
            partial = target / f".{name}.parquet.{os.getpid()}.tmp"
            written.append((partial, path))
            reader = pa.RecordBatchReader.from_stream(table)
            with parquet.ParquetWriter(partial, reader.schema, **options) as writer:
                for batch in reader:
                    writer.write_batch(batch)
        for partial, path in written:
            partial.replace(path)
    finally:
        for partial, _ in written:
            partial.unlink(missing_ok=True)
    return target / "nodes.parquet", target / "edges.parquet"

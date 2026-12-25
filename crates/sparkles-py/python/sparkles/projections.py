"""Helpers that hand an exported graph projection to other tools.

`Dataset.algorithms.export_projection` gives the tables, which any library that reads the
Arrow PyCapsule interface opens by itself. These helpers name them in a DuckDB connection
and write them to Parquet files. DuckDB and pyarrow are not dependencies of this package:
DuckDB is the caller's own connection, and pyarrow is imported when a table is read.
"""

from __future__ import annotations

import os
import stat
from collections.abc import Callable, Iterator
from contextlib import contextmanager, suppress
from importlib import import_module
from pathlib import Path
from threading import Lock
from typing import Any
from uuid import uuid4

from ._sparkles import ProjectionExport

__all__ = ["register_duckdb", "write_parquet"]


def register_duckdb(
    connection: Any, export: ProjectionExport, *, nodes: str = "nodes", edges: str = "edges"
) -> None:
    """Register the two tables of `export` as the views `nodes` and `edges` of a DuckDB
    connection. Each query that names a view reads it from the export again, so the export
    stays open for as long as the views are used."""
    # DuckDB ignores the case of ASCII letters in a name, so the second view would replace
    # the first one. `bytes.lower` changes only these letters.
    if nodes.encode().lower() == edges.encode().lower():
        raise ValueError("the nodes and the edges need different names, apart from their case")
    connection.register(nodes, export.nodes)
    connection.register(edges, export.edges)


def write_parquet(
    export: ProjectionExport, directory: str | os.PathLike[str], **options: Any
) -> tuple[Path, Path]:
    """Write `nodes.parquet` and `edges.parquet` to `directory`, one record batch at a
    time, and return their paths. `options` are those of `pyarrow.parquet.ParquetWriter`.
    The metadata of each schema, with the commit and the definition, is kept in its file.

    Both tables are written and synced under names of their own before a file of an earlier
    export is replaced. A failure keeps the earlier files and leaves no others. An earlier
    file that cannot be put back is kept under the name that the error gives. The
    `sparkles.export` metadata of the two files is the same when they belong together."""
    pa = import_module("pyarrow")
    parquet = import_module("pyarrow.parquet")
    target = Path(directory)
    target.mkdir(parents=True, exist_ok=True)
    paths = target / "nodes.parquet", target / "edges.parquet"
    for path in paths:
        _replaceable(path)
    unique = uuid4().hex
    partial = [target / f".{path.name}.{unique}.tmp" for path in paths]
    created: list[Path] = []
    try:
        for new, table in zip(partial, (export.nodes, export.edges)):
            with open(new, "xb") as file:
                created.append(new)
                reader = pa.RecordBatchReader.from_stream(table)
                with parquet.ParquetWriter(file, reader.schema, **options) as writer:
                    for batch in reader:
                        writer.write_batch(batch)
                file.flush()
                os.fsync(file.fileno())
        _publish(target, list(zip(partial, paths)), unique)
    finally:
        for new in created:
            new.unlink(missing_ok=True)
    return paths


def _replaceable(path: Path) -> bool:
    """Whether there is a file at `path` to replace. Anything but a regular file is
    refused."""
    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        return False
    if not stat.S_ISREG(mode):
        raise FileExistsError(f"{path} is not a regular file")
    return True


def _publish(target: Path, files: list[tuple[Path, Path]], unique: str) -> None:
    """Rename each new file over its path, or put back every earlier file."""
    # each path that has to be put back, with the name its earlier file is kept under
    done: list[tuple[Path, Path | None]] = []
    with _publishing, _locked(target) as sync:
        try:
            for new, path in files:
                old = None
                if _replaceable(path):
                    old = target / f".{path.name}.{unique}.old"
                    try:
                        os.link(path, old)
                    except OSError:
                        # a file system without hard links leaves the name free for a moment
                        path.rename(old)
                done.append((path, old))
                new.replace(path)
            # A failed sync says that the new files may not last, so it is a failure too.
            sync()
        except BaseException as error:
            lost = _restore(done)
            with suppress(OSError):
                sync()
            if lost:
                raise OSError("; ".join([str(error), *lost])) from error
            raise
        for _, old in done:
            if old is not None:
                old.unlink(missing_ok=True)


def _restore(done: list[tuple[Path, Path | None]]) -> list[str]:
    """Put back every earlier file, and tell which ones could not be."""
    lost = []
    for path, old in reversed(done):
        try:
            if old is None:
                path.unlink(missing_ok=True)
                continue
            old.replace(path)
        except OSError as error:
            if old is None:
                lost.append(f"the new {path} could not be removed: {error}")
            else:
                lost.append(
                    f"the earlier {path} is kept as {old}, because it could not be put back: {error}"
                )
            continue
        # a link to a file that never left its place is still there
        with suppress(OSError):
            old.unlink(missing_ok=True)
    return lost


# The files of one call are renamed without those of another between them.
_publishing = Lock()


@contextmanager
def _locked(directory: Path) -> Iterator[Callable[[], None]]:
    """Hold the lock of `directory` against other processes, where the system has one, and
    give a function that makes its renames durable."""
    if os.name == "nt":
        # A directory cannot be opened there.
        yield lambda: None
        return
    handle = os.open(directory, os.O_RDONLY)
    try:
        fcntl = import_module("fcntl")
        try:
            fcntl.flock(handle, fcntl.LOCK_EX)
        except OSError as error:
            raise OSError(
                error.errno, f"the directory cannot be locked: {error.strerror}", str(directory)
            ) from error
        yield lambda: os.fsync(handle)
    finally:
        os.close(handle)

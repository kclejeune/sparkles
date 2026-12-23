"""Optional Arrow export. Each bound value uses lossless RDF term syntax."""

from __future__ import annotations

from importlib import import_module
from typing import Any, Iterator


def stream(source: Any, names: list[str], requested_schema: Any) -> Any:
    pa = import_module("pyarrow")
    schema = pa.schema([(name, pa.large_string()) for name in names])

    def batches() -> Iterator[Any]:
        while batch := source.pull():
            length, buffers = batch
            if not names:
                yield pa.RecordBatch.from_struct_array(pa.array([{}] * length, type=pa.struct([])))
                continue
            columns = [
                pa.Array.from_buffers(
                    pa.large_string(), length, [pa.py_buffer(buf) for buf in column]
                )
                for column in buffers
            ]
            yield pa.RecordBatch.from_arrays(columns, schema=schema)

    # PyArrow owns the capsule, callbacks and buffers, including outstanding
    # arrays after close. Conversion runs on demand with Python attached.
    return pa.RecordBatchReader.from_batches(schema, batches()).__arrow_c_stream__(requested_schema)

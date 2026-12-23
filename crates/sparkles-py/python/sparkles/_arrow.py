"""Optional Arrow export. Each bound value uses lossless RDF term syntax."""

from __future__ import annotations

from importlib import import_module
from typing import Any, Iterator


def stream(source: Any, names: list[str], requested_schema: Any) -> Any:
    pa = import_module("pyarrow")
    schema = pa.schema([(name, pa.large_string()) for name in names])

    def column_array(column: Any, length: int) -> Any:
        owner = pa.foreign_buffer(column.address, column.size, base=column)
        offsets, data = column.offsets, column.data
        return pa.Array.from_buffers(
            pa.large_string(),
            length,
            [owner.slice(0, offsets), owner.slice(offsets, data - offsets), owner.slice(data)],
        )

    def batches() -> Iterator[Any]:
        while batch := source.pull():
            length, buffers = batch
            if not names:
                yield pa.RecordBatch.from_struct_array(
                    pa.Array.from_buffers(pa.struct([]), length, [None], children=[])
                )
            else:
                yield pa.RecordBatch.from_arrays(
                    [column_array(column, length) for column in buffers],
                    schema=schema,
                )
            # Drop the generator's references before admitting another frame.
            del buffers, batch

    # PyArrow owns the capsule, callbacks and buffers, including outstanding
    # arrays after close. Conversion runs on demand with Python attached.
    return pa.RecordBatchReader.from_batches(schema, batches()).__arrow_c_stream__(requested_schema)

"""Optional Arrow export. For SELECT results `src/results/arrow.rs` chooses each column's
type and fills the buffers, and for graph projections `src/projection_export.rs` gives
Arrow IPC messages. This module wraps both in pyarrow arrays without copying."""

from __future__ import annotations

from importlib import import_module
from typing import Any, Iterator

# name, type name, time zone and metadata
_Field = tuple[str, str, "str | None", list[tuple[str, str]]]


def stream(source: Any, fields: list[_Field], requested_schema: Any) -> Any:
    pa = import_module("pyarrow")
    types = {
        "null": pa.null(),
        "bool": pa.bool_(),
        "int64": pa.int64(),
        "float32": pa.float32(),
        "float64": pa.float64(),
        # the engine's decimals have 18 fractional digits
        "decimal": pa.decimal128(38, 18),
        "date32": pa.date32(),
        "utf8": pa.string(),
        "large_utf8": pa.large_string(),
        "dictionary": pa.dictionary(pa.int32(), pa.string()),
    }

    def field_type(name: str, zone: str | None) -> Any:
        return pa.timestamp("us", tz=zone) if name == "timestamp" else types[name]

    schema = pa.schema(
        [
            pa.field(name, field_type(kind, zone), metadata=dict(metadata) or None)
            for name, kind, zone, metadata in fields
        ]
    )

    def column_array(column: Any, type_: Any, length: int) -> Any:
        if type_ == pa.null():
            return pa.nulls(length)
        owner = pa.foreign_buffer(column.address, column.size, base=column)
        buffers = [owner.slice(start, size) for start, size in column.buffers]
        if not pa.types.is_dictionary(type_):
            return pa.Array.from_buffers(type_, length, buffers)
        indices = pa.Array.from_buffers(type_.index_type, length, buffers[:2])
        # each batch has a dictionary of its own terms, so the stream stays bounded
        values = pa.Array.from_buffers(type_.value_type, column.dictionary, [None, *buffers[2:]])
        return pa.DictionaryArray.from_arrays(indices, values)

    def batches() -> Iterator[Any]:
        while batch := source.pull():
            length, columns = batch
            if not fields:
                yield pa.RecordBatch.from_struct_array(
                    pa.Array.from_buffers(pa.struct([]), length, [None], children=[])
                )
            else:
                yield pa.RecordBatch.from_arrays(
                    [
                        column_array(column, type_, length)
                        for column, type_ in zip(columns, schema.types)
                    ],
                    schema=schema,
                )
            # Drop the generator's references before admitting another frame.
            del columns, batch

    # PyArrow owns the capsule, callbacks and buffers, including outstanding
    # arrays after close. Conversion runs on demand with Python attached.
    return pa.RecordBatchReader.from_batches(schema, batches()).__arrow_c_stream__(requested_schema)


def projection_stream(source: Any, requested_schema: Any) -> Any:
    pa = import_module("pyarrow")

    def buffer(message: Any) -> Any:
        return pa.foreign_buffer(message.address, message.size, base=message)

    schema = pa.ipc.read_schema(buffer(source.schema()))

    def batches() -> Iterator[Any]:
        while (message := source.pull()) is not None:
            yield pa.ipc.read_record_batch(buffer(message), schema)
            # Drop the generator's reference before the next message is made.
            del message

    return pa.RecordBatchReader.from_batches(schema, batches()).__arrow_c_stream__(requested_schema)

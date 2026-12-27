"""Async ownership, prepared queries, bulk I/O and admin handles over Sparkles.

Use async context management or aclose for deterministic cleanup. Each Dataset owns
one pinned Python worker; native transactions keep their existing Rust worker.
"""

from __future__ import annotations

import asyncio
from collections import deque
from collections.abc import Callable, Iterable, Mapping, Sequence
from typing import TYPE_CHECKING, Any, Generic, TypeVar, final

from ._aio_admin import (
    AgentMemory,
    Algorithms,
    Backups,
    Branches,
    Evidence,
    Forms,
    Gate,
    GeoIndex,
    GraphOverview,
    GraphQL,
    GraphQLConfig,
    History,
    Indexes,
    Jobs,
    Ontologies,
    Projections,
    Reasoning,
    Schema,
    Settings,
    Snapshots,
    StoredMappings,
    StoredQueries,
    TextIndex,
    Validation,
    VectorIndexes,
    Views,
)
from ._aio_common import (
    _deadline,
    _finish,
    _options,
    _ProgressBridge,
    _remaining,
    _token,
)
from ._aio_transaction import Transaction
from ._aio_worker import _Worker
from ._errors import CancelledError, InvalidInputError
from ._inference import InferenceOverrides
from ._sparkles import CancelToken
from ._sparkles import Dataset as _NativeDataset

if TYPE_CHECKING:
    from ._sparkles import Catalog

_T = TypeVar("_T")
_C = TypeVar("_C", bound="_Cursor[Any]")
__all__ = [
    "AgentMemory",
    "StoredMappings",
    "Backups",
    "Algorithms",
    "Projections",
    "BatchStream",
    "Branches",
    "Dataset",
    "Evidence",
    "Forms",
    "Gate",
    "GeoIndex",
    "GraphOverview",
    "GraphQL",
    "GraphQLConfig",
    "GraphCursor",
    "History",
    "Indexes",
    "Jobs",
    "Ontologies",
    "PreparedQuery",
    "QueryCursor",
    "Reasoning",
    "Schema",
    "Settings",
    "Snapshots",
    "StoredQueries",
    "TextIndex",
    "Transaction",
    "Validation",
    "VectorIndexes",
    "Views",
]


class _PreparedBase:
    def __init__(self, owner: Dataset, native: Any) -> None:
        self._owner = owner
        self._worker = owner._worker
        self._native = native
        self._kind: str = native.kind
        self._text: str = native.text
        self._variables: list[Any] = list(native.variables)
        self._parameters: list[Any] = list(native.parameters)


@final
class PreparedQuery(_PreparedBase):
    """An async handle over a pre-parsed native SPARQL query."""

    @property
    def kind(self) -> str:
        return self._kind

    @property
    def text(self) -> str:
        return self._text

    @property
    def variables(self) -> list[Any]:
        return list(self._variables)

    @property
    def parameters(self) -> list[Any]:
        return list(self._parameters)

    async def _invoke(
        self,
        method: str,
        bindings: Mapping[Any, Any] | None,
        options: dict[str, Any],
        cancel: CancelToken | None,
    ) -> Any:
        deadline = _deadline(options)
        await self._owner._ensure_open()
        token = _token(cancel)
        native = self._native
        return await self._worker.call(
            lambda: getattr(native, method)(
                bindings, **_options(options, token, deadline)
            ),
            token,
        )

    async def query(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> Any:
        return await self._invoke("query", bindings, options, cancel)

    async def select(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> Any:
        return await self._invoke("select", bindings, options, cancel)

    async def ask(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> bool:
        return await self._invoke("ask", bindings, options, cancel)

    async def construct(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> Any:
        return await self._invoke("construct", bindings, options, cancel)

    async def _cursor(
        self,
        method: str,
        bindings: Mapping[Any, Any] | None,
        options: dict[str, Any],
        cancel: CancelToken | None,
        cursor_type: type[_C],
    ) -> _C:
        deadline = _deadline(options)
        await self._owner._ensure_open()
        token = _token(cancel)
        native = self._native
        self._worker.retain()

        def create() -> tuple[Any, dict[str, Any], dict[str, Any], Any]:
            cursor = getattr(native, method)(
                bindings, **_options(options, token, deadline)
            )
            try:
                return (
                    cursor,
                    cursor.stats(),
                    cursor.plan(),
                    getattr(cursor, "variables", None),
                )
            except BaseException:
                cursor.close()
                raise

        try:
            values = await self._worker.call(
                create, token, discard=lambda values: values[0].close()
            )
            return cursor_type(self._worker, token, *values)
        except BaseException:
            await self._worker.release()
            raise

    async def select_cursor(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> QueryCursor:
        return await self._cursor(
            "select_cursor", bindings, options, cancel, QueryCursor
        )

    async def graph_cursor(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> GraphCursor:
        return await self._cursor("graph_cursor", bindings, options, cancel, GraphCursor)

    async def cursor(
        self,
        bindings: Mapping[Any, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        **options: Any,
    ) -> QueryCursor | GraphCursor:
        if self._kind == "select":
            return await self.select_cursor(bindings, cancel=cancel, **options)
        if self._kind in ("construct", "describe"):
            return await self.graph_cursor(bindings, cancel=cancel, **options)
        raise InvalidInputError(
            "ASK queries return a boolean; use ask() instead of cursor()"
        )


def _clone_graphs(
    graphs: Iterable[Any] | None, token: CancelToken, deadline: float | None
) -> list[Any] | None:
    def check() -> None:
        if token.cancelled:
            raise CancelledError("clone cancelled")
        _remaining(deadline)

    check()
    if graphs is None:
        return None
    selected = []
    for graph in graphs:
        check()
        selected.append(graph)
    # The iterator may have blocked or cancelled on its final next() call.
    check()
    return selected


@final
class Dataset:
    """A lazy native dataset whose calls and final thread join stay off the loop."""

    def __init__(
        self,
        path: Any = None,
        *,
        union_default_graph: bool = False,
        group_commit: bool = True,
        allow_service: bool = False,
        service_allowlist: Sequence[str] | None = None,
        allow_private_service: bool = False,
    ) -> None:
        if isinstance(service_allowlist, str):
            raise TypeError("service_allowlist must be a sequence of hosts")
        self._arguments: dict[str, Any] = {
            "path": path,
            "union_default_graph": union_default_graph,
            "group_commit": group_commit,
            "allow_service": allow_service,
            "service_allowlist": None if service_allowlist is None else tuple(service_allowlist),
            "allow_private_service": allow_private_service,
        }
        self._worker = _Worker(
            lambda: CancelledError("operation cancelled before native dispatch")
        )
        self._open_lock = asyncio.Lock()
        self._native: _NativeDataset | None = None
        self._closed = False
        self._close_task: asyncio.Task[None] | None = None

    @classmethod
    async def from_catalog(cls, catalog: Catalog, name: str) -> Dataset:
        """Open a named handle with its own lifetime inside the catalog."""
        owner = cls()
        try:
            owner._native = await owner._worker.call(
                lambda: catalog._async_dataset(name),
                _token(),
                discard=lambda value: value.close(),
            )
            return owner
        except BaseException:
            await owner.aclose()
            raise

    @property
    def closed(self) -> bool:
        return self._closed

    async def _ensure_open(self) -> _NativeDataset:
        self._worker._bind()
        if self._closed:
            raise InvalidInputError("the dataset is closed")
        owns_open = False
        try:
            async with self._open_lock:
                if self._closed:
                    raise InvalidInputError("the dataset is closed")
                if self._native is None:
                    owns_open = True
                    native = await self._worker.call(
                        lambda: _NativeDataset(**self._arguments),
                        _token(),
                        discard=lambda value: value.close(),
                    )
                    if self._closed:
                        await self._worker.call(
                            native.close, _token(), interruptible=False
                        )
                        raise InvalidInputError("the dataset is closed")
                    self._native = native
                return self._native
        except BaseException:
            if owns_open and self._native is None:
                await self.aclose()
            raise

    async def __aenter__(self) -> Dataset:
        await self._ensure_open()
        return self

    async def __aexit__(self, *_args: object) -> bool:
        await self.aclose()
        return False

    async def _invoke(
        self,
        method: str,
        value: str,
        options: dict[str, Any],
        cancel: CancelToken | None,
        *,
        write: bool = False,
    ) -> Any:
        deadline = _deadline(options)
        native = await self._ensure_open()
        token = _token(cancel)
        return await self._worker.call(
            lambda: getattr(native, method)(
                value, **_options(options, token, deadline)
            ),
            token,
            write_completion=write,
        )

    async def _call(
        self,
        fn: Callable[[_NativeDataset], Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        write: bool = False,
    ) -> Any:
        deadline = _deadline({"timeout": timeout})
        native = await self._ensure_open()
        token = _token(cancel)

        def run() -> Any:
            _remaining(deadline)
            return fn(native)

        return await self._worker.call(run, token, write_completion=write)

    async def _controlled(
        self,
        fn: Callable[
            [
                _NativeDataset,
                CancelToken,
                Callable[[float, str], None] | None,
                float | None,
            ],
            Any,
        ],
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
        write: bool = False,
    ) -> Any:
        loop = self._worker._bind()
        deadline = _deadline({"timeout": timeout})
        native = await self._ensure_open()
        token = _token(cancel)
        bridge = _ProgressBridge(loop, progress)
        try:
            return await self._worker.call(
                lambda: fn(native, token, bridge.callback, _remaining(deadline)),
                token,
                write_completion=write,
            )
        finally:
            bridge.close()

    async def prepare(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> PreparedQuery:
        native = await self._call(
            lambda ds: ds.prepare(query, base_iri=base_iri, prefixes=prefixes),
            cancel=cancel,
            timeout=timeout,
        )
        return PreparedQuery(self, native)

    async def query(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> Any:
        return await self._invoke("query", query, options, cancel)

    async def select(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> Any:
        return await self._invoke("select", query, options, cancel)

    async def ask(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> bool:
        return await self._invoke("ask", query, options, cancel)

    async def construct(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> Any:
        return await self._invoke("construct", query, options, cancel)

    async def update(
        self, update: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> Any:
        return await self._invoke("update", update, options, cancel, write=True)

    async def load(
        self,
        input: Any = None,
        format: Any = None,
        *,
        path: Any = None,
        base_iri: str | None = None,
        to_graph: Any = None,
        compression: str | None = None,
        lenient: bool = False,
        mapping: Any = None,
        template: Any = None,
        key: str | None = None,
        lookup: bool = False,
        parse_mode: str = "auto",
        auto_buffer_bytes: int | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.load(
                input,
                format,
                path=path,
                base_iri=base_iri,
                to_graph=to_graph,
                compression=compression,
                lenient=lenient,
                mapping=mapping,
                template=template,
                key=key,
                lookup=lookup,
                parse_mode=parse_mode,
                auto_buffer_bytes=auto_buffer_bytes,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def load_files(
        self,
        paths: Iterable[Any],
        *,
        to_graph: Any = None,
        parse_mode: str = "auto",
        auto_buffer_bytes: int | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int:
        deadline = _deadline({"timeout": timeout})

        def load(ds: _NativeDataset, tok: CancelToken, prog: Any, _: float | None) -> int:
            # The native multi-file loader requires all paths for a single commit.
            files = []
            for path in paths:
                if tok.cancelled:
                    raise CancelledError("load_files cancelled")
                _remaining(deadline)
                files.append(path)
            return ds.load_files(
                files,
                to_graph=to_graph,
                parse_mode=parse_mode,
                auto_buffer_bytes=auto_buffer_bytes,
                cancel=tok,
                progress=prog,
                timeout=_remaining(deadline),
            )

        return await self._controlled(
            load, cancel=cancel, progress=progress, timeout=timeout, write=True
        )

    async def dump(
        self,
        output: Any = None,
        format: Any = None,
        *,
        from_graph: Any = None,
        compression: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        max_bytes: int | None = None,
    ) -> bytes | None:
        return await self._controlled(
            lambda ds, tok, _, rem: ds.dump(
                output, format, from_graph=from_graph, compression=compression,
                cancel=tok, timeout=rem, max_bytes=max_bytes,
            ),
            cancel=cancel,
            timeout=timeout,
            write=output is not None,
        )

    async def replace(
        self,
        input: Any = None,
        *,
        format: Any = None,
        path: Any = None,
        target: Any = None,
        base_iri: str | None = None,
        compression: str | None = None,
        lenient: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.replace(
                input,
                format=format,
                path=path,
                target=target,
                base_iri=base_iri,
                compression=compression,
                lenient=lenient,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def apply_patch(
        self,
        data: str | bytes,
        binary: bool = False,
        *,
        message: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, _, rem: ds.apply_patch(
                data, binary, message=message, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def add(
        self,
        quad: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: ds.add(quad), cancel=cancel, timeout=timeout, write=True
        )

    async def remove(
        self,
        quad: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: ds.remove(quad), cancel=cancel, timeout=timeout, write=True
        )

    async def extend(
        self,
        quads: Iterable[Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> int:
        deadline = _deadline({"timeout": timeout})
        native = await self._ensure_open()
        token = _token(cancel)

        def run() -> int:
            rem = _remaining(deadline)
            return native.extend(quads, cancel=token, timeout=rem)

        return await self._worker.call(run, token, write_completion=True)

    async def contains(
        self,
        quad: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: quad in ds, cancel=cancel, timeout=timeout
        )

    async def contains_all(
        self,
        quads: Iterable[Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[bool]:
        async with await self.probe_cursor(quads, cancel=cancel, timeout=timeout) as stream:
            return [answer async for answer in stream]

    async def count(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int:
        return await self._call(lambda ds: len(ds), cancel=cancel, timeout=timeout)

    async def named_graphs(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[Any]:
        return await self._call(
            lambda ds: ds.named_graphs(), cancel=cancel, timeout=timeout
        )

    async def quads_for_pattern(
        self,
        subject: Any = None,
        predicate: Any = None,
        object: Any = None,
        graph_name: Any = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[Any]:
        async with await self.quad_cursor(
            subject, predicate, object, graph_name, cancel=cancel, timeout=timeout
        ) as stream:
            return [quad async for quad in stream]

    async def quad_cursor(
        self,
        subject: Any = None,
        predicate: Any = None,
        object: Any = None,
        graph_name: Any = None,
        *,
        batch_rows: int = 1024,
        batch_bytes: int = 1048576,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> BatchStream[Any]:
        """Stream one quad pattern from the snapshot at cursor creation."""
        return await self._batches(
            lambda ds: ds._quad_batches(subject, predicate, object, graph_name),
            batch_rows,
            batch_bytes,
            cancel,
            timeout,
        )

    async def probe_cursor(
        self,
        quads: Iterable[Any],
        *,
        batch_rows: int = 1024,
        batch_bytes: int = 1048576,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> BatchStream[bool]:
        """Read the input on the worker and test every quad against one snapshot."""
        return await self._batches(
            lambda ds: ds._probe_batches(quads),
            batch_rows,
            batch_bytes,
            cancel,
            timeout,
        )

    async def _batches(
        self,
        create: Callable[[Any], Any],
        rows: int,
        size: int,
        cancel: CancelToken | None,
        timeout: float | None,
    ) -> BatchStream[Any]:
        if any(type(n) is not int or n <= 0 for n in (rows, size)):
            raise InvalidInputError("batch limits must be positive integers")
        deadline = _deadline({"timeout": timeout})
        native = await self._ensure_open()
        token = _token(cancel)
        self._worker.retain()

        def open_stream() -> Any:
            _remaining(deadline)
            return create(native)

        try:
            source = await self._worker.call(
                open_stream, token, discard=lambda s: s.close()
            )
            return BatchStream(self._worker, token, source, rows, size, deadline)
        except BaseException:
            await self._worker.release()
            raise

    async def clear_graph(
        self,
        graph_name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> int:
        return await self._call(
            lambda ds: ds.clear_graph(graph_name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def clear(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None:
        await self._call(
            lambda ds: ds.clear(), cancel=cancel, timeout=timeout, write=True
        )

    async def prefixes(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, str]:
        return await self._call(lambda ds: ds.prefixes, cancel=cancel, timeout=timeout)

    async def set_prefix(
        self,
        prefix: str,
        iri: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        await self._call(
            lambda ds: ds.set_prefix(prefix, iri),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def remove_prefix(
        self,
        prefix: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: ds.remove_prefix(prefix),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def head_commit(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        return await self._call(
            lambda ds: ds.head_commit, cancel=cancel, timeout=timeout
        )

    async def compact(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.compact(
                cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def backup(
        self,
        directory: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> str:
        return await self._call(
            lambda ds: ds.backup(directory), cancel=cancel, timeout=timeout, write=True
        )

    async def clone_to(
        self,
        directory: Any,
        *,
        at: int | str | None = None,
        graphs: Iterable[Any] | None = None,
        inferences: str = "copy",
        jobs: str = "drop",
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        deadline = _deadline({"timeout": timeout})
        return await self._controlled(
            lambda ds, tok, prog, _: ds.clone_to(
                directory,
                at=at,
                graphs=_clone_graphs(graphs, tok, deadline),
                inferences=inferences,
                jobs=jobs,
                cancel=tok,
                progress=prog,
                timeout=_remaining(deadline),
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def clone_to_memory(
        self,
        *,
        at: int | str | None = None,
        graphs: Iterable[str] | None = None,
        inferences: str = "copy",
        jobs: str = "drop",
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Dataset:
        """Return an independent owner, closing any unclaimed native clone."""
        loop = self._worker._bind()
        deadline = _deadline({"timeout": timeout})
        native = await self._ensure_open()
        token = _token(cancel)
        bridge = _ProgressBridge(loop, progress)
        try:
            clone = await self._worker.call(
                lambda: native.clone_to_memory(
                    at=at,
                    graphs=_clone_graphs(graphs, token, deadline),
                    inferences=inferences,
                    jobs=jobs,
                    cancel=token,
                    progress=bridge.callback,
                    timeout=_remaining(deadline),
                ),
                token,
                discard=lambda value: value.close(),
            )
        finally:
            bridge.close()
        owner = Dataset()
        owner._worker._bind()
        owner._native = clone
        return owner

    async def stats(
        self,
        *,
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.stats(
                at=at, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def explain(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        at: int | str | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._call(
            lambda ds: ds.explain(
                query,
                base_iri=base_iri,
                prefixes=prefixes,
                at=at,
                include_inferred=include_inferred,
                inference=inference,
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def clear_cache(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None:
        await self._call(lambda ds: ds.clear_cache(), cancel=cancel, timeout=timeout)

    async def run_mapping(
        self,
        text: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.run_mapping(
                text, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    @property
    def algorithms(self) -> Algorithms:
        return Algorithms(self)

    @property
    def mappings(self) -> StoredMappings:
        return StoredMappings(self)

    def backups(self, repository: Any) -> Backups:
        return Backups(self, repository)

    @property
    def snapshots(self) -> Snapshots:
        return Snapshots(self)

    @property
    def history(self) -> History:
        return History(self)

    @property
    def reasoning(self) -> Reasoning:
        return Reasoning(self)

    @property
    def validation(self) -> Validation:
        return Validation(self)

    @property
    def branches(self) -> Branches:
        return Branches(self)

    @property
    def schema(self) -> Schema:
        return Schema(self)

    @property
    def settings(self) -> Settings:
        return Settings(self)

    @property
    def indexes(self) -> Indexes:
        return Indexes(self)

    @property
    def queries(self) -> StoredQueries:
        return StoredQueries(self)

    @property
    def graph(self) -> GraphOverview:
        """Return the async graph overview handle."""
        return GraphOverview(self)

    @property
    def forms(self) -> Forms:
        """Return the async shape-driven forms handle."""
        return Forms(self)

    @property
    def agent_memory(self) -> AgentMemory:
        """Return the async agent memory handle."""
        return AgentMemory(self)

    @property
    def evidence(self) -> Evidence:
        """Return the async evidence handle."""
        return Evidence(self)

    @property
    def ontology(self) -> Ontologies:
        """Return the async OWL 2 ontology handle."""
        return Ontologies(self)

    @property
    def jobs(self) -> Jobs:
        """Return the async background jobs handle."""
        return Jobs(self)

    @property
    def gate(self) -> Gate:
        """Return the async branch merge gate handle."""
        return Gate(self)

    @property
    def views(self) -> Views:
        """Return the async incremental views handle."""
        return Views(self)

    @property
    def graphql(self) -> GraphQL:
        """Return the async GraphQL handle."""
        return GraphQL(self)

    async def _cursor(
        self,
        method: str,
        query: str,
        options: dict[str, Any],
        cancel: CancelToken | None,
        cursor_type: type[_C],
    ) -> _C:
        deadline = _deadline(options)
        native = await self._ensure_open()
        token = _token(cancel)
        self._worker.retain()

        def create() -> tuple[Any, dict[str, Any], dict[str, Any], Any]:
            cursor = getattr(native, method)(
                query, **_options(options, token, deadline)
            )
            try:
                return (
                    cursor,
                    cursor.stats(),
                    cursor.plan(),
                    getattr(cursor, "variables", None),
                )
            except BaseException:
                cursor.close()
                raise

        try:
            values = await self._worker.call(
                create, token, discard=lambda values: values[0].close()
            )
            return cursor_type(self._worker, token, *values)
        except BaseException:
            await self._worker.release()
            raise

    async def select_cursor(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> QueryCursor:
        return await self._cursor("select_cursor", query, options, cancel, QueryCursor)

    async def graph_cursor(
        self, query: str, *, cancel: CancelToken | None = None, **options: Any
    ) -> GraphCursor:
        return await self._cursor("graph_cursor", query, options, cancel, GraphCursor)

    def transaction(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Transaction:
        return Transaction(self, cancel=cancel, timeout=timeout)

    async def aclose(self) -> None:
        self._worker._bind()
        if self._close_task is None:
            self._closed = True
            self._worker.cancel_calls()
            self._close_task = asyncio.create_task(self._close())
        await _finish(self._close_task)

    async def _close(self) -> None:
        try:
            async with self._open_lock:
                native, self._native = self._native, None
                if native is not None:
                    await self._worker.call(native.close, _token(), interruptible=False)
        finally:
            await self._worker.release()


class BatchStream(Generic[_T]):
    """A single-consumer, loop-bound iterator holding one worker lease."""

    def __init__(
        self,
        worker: _Worker,
        token: CancelToken,
        native: Any,
        rows: int,
        size: int,
        deadline: float | None,
    ) -> None:
        self._worker, self._token, self._native = worker, token, native
        self._rows, self._size, self._deadline = rows, size, deadline
        self._pending: deque[_T] = deque()
        self._emitted = 0
        self._closed = False
        self._busy = False
        self._error: BaseException | None = None
        self._close_task: asyncio.Task[None] | None = None

    async def _fetch(self) -> Any:
        def read() -> Any:
            result = self._native._next_batch(
                self._rows, self._size, self._token, _remaining(self._deadline)
            )
            _remaining(self._deadline)
            if self._token.cancelled:
                raise CancelledError("stream cancelled")
            return result

        return await self._worker.call(read, self._token)

    def __aiter__(self) -> BatchStream[_T]:
        return self

    async def __aenter__(self) -> BatchStream[_T]:
        self._worker._bind()
        return self

    async def __aexit__(self, *_args: object) -> bool:
        await self.aclose()
        return False

    async def __anext__(self) -> _T:
        self._worker._bind()
        if self._error is not None:
            raise InvalidInputError("the cursor failed") from self._error
        if self._closed:
            raise StopAsyncIteration
        if self._busy:
            raise InvalidInputError("a cursor operation is in progress")
        self._busy = True
        try:
            if self._token.cancelled:
                raise CancelledError("stream cancelled")
            _remaining(self._deadline)
            if not self._pending:
                rows = await self._fetch()
                if rows is None:
                    self._busy = False
                    await self.aclose()
                    raise StopAsyncIteration
                if self._closed:
                    await self.aclose()
                    raise StopAsyncIteration
                self._pending.extend(rows)
                if not self._pending:
                    raise InvalidInputError(
                        "an empty native batch is not end of stream"
                    )
            result = self._pending.popleft()
            self._emitted += 1
            return result
        except StopAsyncIteration:
            if not self._closed:
                await self.aclose()
            raise
        except BaseException as error:
            self._error = InvalidInputError(str(error))
            try:
                await self.aclose()
            except BaseException as cleanup:
                raise error from cleanup
            raise
        finally:
            self._busy = False

    async def aclose(self) -> None:
        self._worker._bind()
        if self._close_task is None:
            self._closed = True
            self._token.cancel()
            self._close_task = asyncio.create_task(self._close())
        await _finish(self._close_task)

    async def _close(self) -> None:
        try:
            await self._worker.call(self._native.close, _token(), interruptible=False)
        finally:
            self._pending.clear()
            self._native = None
            await self._worker.release()


class _Cursor(BatchStream[_T]):
    def __init__(
        self,
        worker: _Worker,
        token: CancelToken,
        native: Any,
        stats: dict[str, Any],
        plan: dict[str, Any],
        variables: Any,
    ) -> None:
        super().__init__(worker, token, native, 0, 0, None)
        self._stats, self._plan, self._variables = stats, plan, variables

    @property
    def status(self) -> str:
        if self._error is not None:
            return "failed"
        status = self._stats["status"]
        return "open" if status == "complete" and self._pending else status

    async def _fetch(self) -> Any:
        native = self._native

        def fetch() -> tuple[Any, dict[str, Any]]:
            return native._next_batch(), native.stats()

        rows, self._stats = await self._worker.call(fetch, self._token)
        return rows

    async def serialize(
        self, output: Any = None, format: str | None = None, *, partial: bool = False
    ) -> bytes | None:
        """Consume the cursor. After iteration, partial=True writes only the suffix."""
        self._worker._bind()
        if self._closed or self._busy:
            raise InvalidInputError("expected an idle open cursor")
        if self._emitted and partial is not True:
            raise InvalidInputError("use partial=True to serialize only remaining rows")
        native = self._native
        if format is None:
            format = "json" if isinstance(self, QueryCursor) else "turtle"

        def write() -> tuple[bytes | None, int]:
            if self._emitted:
                data = native._serialize_remaining(list(self._pending), output, format)
            else:
                data = native.serialize(output, format)
            return data, native.stats()["emittedRows"]

        self._busy = True
        try:
            result, self._emitted = await self._worker.call(
                write, self._token, write_completion=output is not None
            )
            self._pending.clear()
            return result
        except BaseException as error:
            self._error = InvalidInputError(str(error))
            raise
        finally:
            self._busy = False
            await self.aclose()

    async def stats(self) -> dict[str, Any]:
        self._worker._bind()
        if self._busy:
            raise InvalidInputError("a cursor operation is in progress")
        if not self._closed:
            self._stats = await self._worker.call(
                self._native.stats, _token(), interruptible=False
            )
        return dict(self._stats, status=self.status, emittedRows=self._emitted)

    async def plan(self) -> dict[str, Any]:
        self._worker._bind()
        if self._busy:
            raise InvalidInputError("a cursor operation is in progress")
        if not self._closed:
            self._plan = await self._worker.call(
                self._native.plan, _token(), interruptible=False
            )
        return dict(self._plan)

    async def _close(self) -> None:
        pending = bool(self._pending) or self._busy
        native = self._native
        try:

            # The plan is read before the close as well, so that a close that fails
            # still leaves the plan as the last batch left it.
            def close() -> tuple[Any, Any, BaseException | None]:
                try:
                    before = native.plan()
                except BaseException:
                    before = None
                try:
                    native.close()
                    return native.stats(), native.plan(), None
                except BaseException as error:
                    return None, before, error

            stats, plan, error = await self._worker.call(
                close, _token(), interruptible=False
            )
            if plan is not None:
                self._plan = plan
            if error is not None:
                raise error
            self._stats = stats
            if pending and self._stats["status"] == "complete":
                self._stats = dict(self._stats, status="stopped")
        finally:
            self._pending.clear()
            self._native = None
            await self._worker.release()


@final
class QueryCursor(_Cursor[Any]):
    @property
    def variables(self) -> list[Any]:
        return list(self._variables)


@final
class GraphCursor(_Cursor[Any]):
    pass

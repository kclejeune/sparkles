"""Async administration handles over Sparkles' native dataset property handles.

Every call dispatches on the owning Dataset's pinned off-loop worker thread, preserving
loop affinity, owned cancellation tokens, deadline budgets and write-completion rules.
"""

from __future__ import annotations

import builtins
from collections.abc import Callable, Iterable, Mapping, Sequence
from typing import Any, Literal, Protocol, final

from ._aio_common import _deadline, _ProgressBridge, _remaining, _token
from ._aio_worker import _Worker
from ._inference import EffectiveInference, InferenceOverrides, InferencePolicy
from ._sparkles import CancelToken

_OMITTED: Any = object()


class _AdminOwner(Protocol):
    _worker: _Worker

    async def _ensure_open(self) -> Any: ...


class _HandleBase:
    def __init__(self, owner: _AdminOwner) -> None:
        self._owner = owner
        self._worker = owner._worker

    async def _call(
        self,
        fn: Callable[[Any], Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        write: bool = False,
    ) -> Any:
        deadline = _deadline({"timeout": timeout})
        native = await self._owner._ensure_open()
        token = _token(cancel)

        def run() -> Any:
            _remaining(deadline)
            return fn(native)

        return await self._worker.call(run, token, write_completion=write)

    async def _controlled(
        self,
        fn: Callable[[Any, CancelToken, Callable[[float, str], None] | None, float | None], Any],
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
        write: bool = False,
    ) -> Any:
        loop = self._worker._bind()
        deadline = _deadline({"timeout": timeout})
        native = await self._owner._ensure_open()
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


@final
class Snapshots(_HandleBase):
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[Any]:
        return await self._call(
            lambda ds: ds.snapshots.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.snapshots.get(name), cancel=cancel, timeout=timeout
        )

    async def create(
        self,
        name: str,
        *,
        at: int | str | None = None,
        note: str | None = None,
        expires_ms: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.snapshots.create(
                name, at=at, note=note, expires_ms=expires_ms
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: ds.snapshots.delete(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class History(_HandleBase):
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any]:
        return await self._call(
            lambda ds: ds.history.status(), cancel=cancel, timeout=timeout
        )

    async def commit(
        self,
        reference: int | str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.history.commit(reference), cancel=cancel, timeout=timeout
        )

    async def commits(
        self,
        limit: int = 100,
        *,
        before: int | None = None,
        after: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[Any]:
        return await self._call(
            lambda ds: ds.history.commits(limit, before=before, after=after),
            cancel=cancel,
            timeout=timeout,
        )

    async def diff(
        self,
        from_commit: int | str,
        to_commit: int | str | None = None,
        *,
        graph: Any = None,
        max_quads: int = 0,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.history.diff(
                from_commit,
                to_commit,
                graph=graph,
                max_quads=max_quads,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def changes(
        self,
        after: int,
        *,
        max_commits: int = 100,
        max_quads: int = 0,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.history.changes(
                after,
                max_commits=max_commits,
                max_quads=max_quads,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def prune(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int:
        return await self._call(
            lambda ds: ds.history.prune(), cancel=cancel, timeout=timeout, write=True
        )


@final
class Reasoning(_HandleBase):
    async def query_setting(self) -> InferencePolicy | None:
        return await self._call(lambda ds: ds.reasoning.query_setting())

    async def set_query_setting(self, setting: InferencePolicy | None) -> None:
        await self._call(lambda ds: ds.reasoning.set_query_setting(setting), write=True)

    async def effective(self, *, include_inferred: bool | None = None, inference: InferenceOverrides | None = None) -> EffectiveInference:
        return await self._call(lambda ds: ds.reasoning.effective(include_inferred=include_inferred, inference=inference))

    async def run(
        self,
        profile: Any = "rdfs",
        *,
        rules: str | None = None,
        inputs: Mapping[str, Any] | None = None,
        incremental: bool = True,
        max_inferred: int | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.reasoning.run(
                profile,
                rules=rules,
                inputs=inputs,
                incremental=incremental,
                max_inferred=max_inferred,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def clear(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int:
        return await self._call(
            lambda ds: ds.reasoning.clear(), cancel=cancel, timeout=timeout, write=True
        )

    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None:
        return await self._call(
            lambda ds: ds.reasoning.status(), cancel=cancel, timeout=timeout
        )


@final
class Validation(_HandleBase):
    async def shacl(
        self,
        shapes: str | bytes | None = None,
        *,
        format: Any = None,
        shapes_graph: Any = None,
        data_graph: Any = None,
        include_inferred: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.validation.shacl(
                shapes,
                format=format,
                shapes_graph=shapes_graph,
                data_graph=data_graph,
                include_inferred=include_inferred,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def shex(
        self,
        schema: str,
        shape_map: str,
        *,
        format: str | None = None,
        data_graph: Any = None,
        include_inferred: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.validation.shex(
                schema,
                shape_map,
                format=format,
                data_graph=data_graph,
                include_inferred=include_inferred,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )


@final
class Branches(_HandleBase):
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[dict[str, Any]]:
        return await self._call(
            lambda ds: ds.branches.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._call(
            lambda ds: ds.branches.get(name), cancel=cancel, timeout=timeout
        )

    async def create(
        self,
        name: str,
        *,
        from_branch: str | None = None,
        at: int | str | None = None,
        note: str | None = None,
        protected: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        def run(
            ds: Any,
            tok: CancelToken,
            prog: Callable[[float, str], None] | None,
            rem: float | None,
        ) -> dict[str, Any]:
            kwargs: dict[str, Any] = {
                "at": at,
                "note": note,
                "protected": protected,
                "cancel": tok,
                "progress": prog,
                "timeout": rem,
            }
            if from_branch is not None:
                kwargs["from_branch"] = from_branch
            return ds.branches.create(name, **kwargs)

        return await self._controlled(
            run,
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def update(
        self,
        name: str,
        *,
        protected: bool | None = None,
        note: Any = _OMITTED,
        new_name: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        def run(ds: Any) -> dict[str, Any]:
            if note is _OMITTED:
                return ds.branches.update(
                    name, protected=protected, new_name=new_name
                )
            return ds.branches.update(
                name, protected=protected, note=note, new_name=new_name
            )

        return await self._call(run, cancel=cancel, timeout=timeout, write=True)

    async def delete(
        self,
        name: str,
        *,
        force: bool = False,
        reparent: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        await self._call(
            lambda ds: ds.branches.delete(name, force=force, reparent=reparent),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def merge(
        self,
        source: str,
        target: str | None = None,
        *,
        scope: str = "cell",
        squash: bool = False,
        message: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        def run(
            ds: Any,
            tok: CancelToken,
            prog: Callable[[float, str], None] | None,
            rem: float | None,
        ) -> dict[str, Any]:
            kwargs: dict[str, Any] = {
                "scope": scope,
                "squash": squash,
                "message": message,
                "cancel": tok,
                "progress": prog,
                "timeout": rem,
            }
            if target is not None:
                return ds.branches.merge(source, target, **kwargs)
            return ds.branches.merge(source, **kwargs)

        return await self._controlled(
            run,
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )


@final
class _SettingHandle(_HandleBase):
    def __init__(self, owner: _AdminOwner, attr: str) -> None:
        super().__init__(owner)
        self._attr = attr

    async def get(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        return await self._call(
            lambda ds: getattr(ds.settings, self._attr).get(),
            cancel=cancel,
            timeout=timeout,
        )

    async def set(
        self,
        *args: Any,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **kwargs: Any,
    ) -> Any:
        return await self._call(
            lambda ds: getattr(ds.settings, self._attr).set(*args, **kwargs),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def reset(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        return await self._call(
            lambda ds: getattr(ds.settings, self._attr).reset(),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class Schema(_HandleBase):
    async def report(
        self,
        *,
        graph: str = "default",
        declared_graph: str | None = None,
        include_inferred: bool = True,
        at: int | str | None = None,
        limit: int = 1000,
        cursor: str | None = None,
        max_entries: int = 100000,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.schema.report(
                graph=graph,
                declared_graph=declared_graph,
                include_inferred=include_inferred,
                at=at,
                limit=limit,
                cursor=cursor,
                max_entries=max_entries,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )


@final
class Settings(_HandleBase):
    @property
    def describe(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "describe")

    @property
    def compaction(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "compaction")

    @property
    def retention(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "retention")

    @property
    def quota(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "quota")

    @property
    def aggregate_errors(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "aggregate_errors")

    @property
    def change_log(self) -> _SettingHandle:
        return _SettingHandle(self._owner, "change_log")


@final
class TextIndex(_HandleBase):
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None:
        return await self._call(
            lambda ds: ds.indexes.text.status(), cancel=cancel, timeout=timeout
        )

    async def enable(
        self,
        config: Mapping[str, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.text.enable(
                config, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def disable(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None:
        await self._call(
            lambda ds: ds.indexes.text.disable(),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def rebuild(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.text.rebuild(
                cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )


@final
class GeoIndex(_HandleBase):
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None:
        return await self._call(
            lambda ds: ds.indexes.geo.status(), cancel=cancel, timeout=timeout
        )

    async def enable(
        self,
        config: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._call(
            lambda ds: ds.indexes.geo.enable(config),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def disable(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None:
        await self._call(
            lambda ds: ds.indexes.geo.disable(),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def rebuild(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None:
        await self._call(
            lambda ds: ds.indexes.geo.rebuild(),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def wait(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.geo.wait(
                cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )


@final
class VectorIndexes(_HandleBase):
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[dict[str, Any]]:
        return await self._call(
            lambda ds: ds.indexes.vector.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None:
        return await self._call(
            lambda ds: ds.indexes.vector.get(name), cancel=cancel, timeout=timeout
        )

    async def put(
        self,
        name: str,
        config: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.vector.put(
                name, config, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def drop(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        await self._call(
            lambda ds: ds.indexes.vector.drop(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def rebuild(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        await self._call(
            lambda ds: ds.indexes.vector.rebuild(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def wait(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.vector.wait(
                name, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def projection(
        self,
        name: str,
        *,
        method: str = "pca",
        sample: int = 100000,
        seed: int = 24301,
        iterations: int = 100,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.indexes.vector.projection(
                name,
                method=method,
                sample=sample,
                seed=seed,
                iterations=iterations,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )


@final
class Indexes(_HandleBase):
    @property
    def text(self) -> TextIndex:
        return TextIndex(self._owner)

    @property
    def geo(self) -> GeoIndex:
        return GeoIndex(self._owner)

    @property
    def vector(self) -> VectorIndexes:
        return VectorIndexes(self._owner)


@final
class StoredQueries(_HandleBase):
    async def list(
        self,
        *,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[dict[str, Any]]:
        return await self._call(
            lambda ds: ds.queries.list(owner=owner), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: str,
        *,
        version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None:
        return await self._call(
            lambda ds: ds.queries.get(name, version=version, owner=owner),
            cancel=cancel,
            timeout=timeout,
        )

    async def versions(
        self,
        name: str,
        *,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[dict[str, Any]] | None:
        return await self._call(
            lambda ds: ds.queries.versions(name, owner=owner),
            cancel=cancel,
            timeout=timeout,
        )

    async def put(
        self,
        name: str,
        query: str,
        *,
        parameters: Mapping[str, Any] | None = None,
        description: str | None = None,
        results: str | None = None,
        mcp: bool = True,
        kind: str = "query",
        author: str | None = None,
        message: str | None = None,
        if_version: int | None = None,
        owner: str | None = None,
        preconditions: Sequence[Mapping[str, str]] | None = None,
        review: bool = False,
        metric: Mapping[str, Any] | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]:
        return await self._call(
            lambda ds: ds.queries.put(
                name,
                query,
                parameters=parameters,
                description=description,
                results=results,
                mcp=mcp,
                kind=kind,
                preconditions=preconditions,
                review=review,
                metric=metric,
                owner=owner,
                author=author,
                message=message,
                if_version=if_version,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete(
        self,
        name: str,
        *,
        if_version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool:
        return await self._call(
            lambda ds: ds.queries.delete(name, if_version=if_version, owner=owner),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def run(
        self,
        name: str,
        params: Mapping[str, Any] | None = None,
        *,
        version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
        **query_kwargs: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.queries.run(
                name,
                params,
                version=version,
                owner=owner,
                cancel=tok,
                progress=prog,
                timeout=rem,
                **query_kwargs,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def update(
        self,
        name: Any,
        params: Any = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.queries.update(
                name, params, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


def _materialize_quads(quads: Iterable[Any]) -> list[Any]:
    return list(quads)


@final
class Projections(_HandleBase):
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        return await self._call(
            lambda ds: ds.algorithms.projections.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.algorithms.projections.get(name),
            cancel=cancel,
            timeout=timeout,
        )

    async def put(
        self,
        name: Any,
        definition: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.algorithms.projections.put(name, definition, **options),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.algorithms.projections.delete(name, **options),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class Algorithms(_HandleBase):
    @property
    def projections(self) -> Projections:
        return Projections(self._owner)

    async def query_text(
        self,
        request: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.algorithms.query_text(request, **options),
            cancel=cancel,
            timeout=timeout,
        )

    async def run(
        self,
        request: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.algorithms.run(
                request, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def stats(
        self,
        request: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.algorithms.stats(
                request, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def run_write(
        self,
        request: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        progress: Callable[[float, str], None] | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.algorithms.run_write(
                request, cancel=tok, timeout=rem, progress=prog, **options
            ),
            cancel=cancel,
            timeout=timeout,
            progress=progress,
            write=True,
        )

    async def export_projection(
        self,
        projection: Any = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.algorithms.export_projection(
                projection, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
        )


@final
class Backups(_HandleBase):
    def __init__(self, owner: _AdminOwner, repository: Any) -> None:
        super().__init__(owner)
        self._repository = repository

    async def create(
        self,
        name: Any = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        progress: Callable[[float, str], None] | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.backups(self._repository).create(
                name, cancel=tok, timeout=rem, progress=prog, **options
            ),
            cancel=cancel,
            timeout=timeout,
            progress=progress,
            write=True,
        )

    async def list(
        self,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.backups(self._repository).list(**options),
            cancel=cancel,
            timeout=timeout,
        )

    async def get(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.backups(self._repository).get(name),
            cancel=cancel,
            timeout=timeout,
        )

    async def delete(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.backups(self._repository).delete(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def verify(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        progress: Callable[[float, str], None] | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.backups(self._repository).verify(
                name, cancel=tok, timeout=rem, progress=prog, **options
            ),
            cancel=cancel,
            timeout=timeout,
            progress=progress,
        )

    async def restore_to_dir(
        self,
        name: Any,
        directory: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        progress: Callable[[float, str], None] | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.backups(self._repository).restore_to_dir(
                name, directory, cancel=tok, timeout=rem, progress=prog, **options
            ),
            cancel=cancel,
            timeout=timeout,
            progress=progress,
            write=True,
        )

    async def run_policy(
        self,
        policy: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        progress: Callable[[float, str], None] | None = None,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.backups(self._repository).run_policy(
                policy, cancel=tok, timeout=rem, progress=prog
            ),
            cancel=cancel,
            timeout=timeout,
            progress=progress,
            write=True,
        )


@final
class StoredMappings(_HandleBase):
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        return await self._call(
            lambda ds: ds.mappings.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.mappings.get(name, **options), cancel=cancel, timeout=timeout
        )

    async def versions(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        return await self._call(
            lambda ds: ds.mappings.versions(name), cancel=cancel, timeout=timeout
        )

    async def put(
        self,
        name: Any,
        text: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.mappings.put(name, text, **options),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._call(
            lambda ds: ds.mappings.delete(name, **options),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def run(
        self,
        name: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> Any:
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.mappings.run(
                name, cancel=tok, timeout=rem, **options
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class GraphQLConfig(_HandleBase):
    """Async handle over a dataset's GraphQL configuration."""

    async def get(
        self,
        *,
        version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return the active or requested GraphQL configuration version."""
        return await self._call(
            lambda ds: ds.graphql.config.get(version=version),
            cancel=cancel,
            timeout=timeout,
        )

    async def set(
        self,
        config: Mapping[str, Any],
        *,
        author: str | None = None,
        message: str | None = None,
        if_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Store a new GraphQL configuration version."""
        return await self._call(
            lambda ds: ds.graphql.config.set(
                config, author=author, message=message, if_version=if_version
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def reset(
        self,
        *,
        if_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Reset the GraphQL configuration to its default state."""
        return await self._call(
            lambda ds: ds.graphql.config.reset(if_version=if_version),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class GraphQL(_HandleBase):
    """Async handle over a dataset's GraphQL schema and execution API."""

    @property
    def config(self) -> GraphQLConfig:
        """Return the GraphQL configuration handle."""
        return GraphQLConfig(self._owner)

    async def versions(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """List stored GraphQL configuration versions."""
        return await self._call(
            lambda ds: ds.graphql.versions(), cancel=cancel, timeout=timeout
        )

    async def sdl(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """Return the active GraphQL SDL schema, if configured."""
        return await self._call(
            lambda ds: ds.graphql.sdl(), cancel=cancel, timeout=timeout
        )

    async def execute(
        self,
        query: str,
        variables: Mapping[str, Any] | None = None,
        operation_name: str | None = None,
        *,
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Execute a GraphQL query against the dataset."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.graphql.execute(
                query,
                variables,
                operation_name,
                at=at,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def draft(
        self,
        *,
        source: str | None = None,
        shapes_graph: str | None = None,
        graph: str = "default",
        support: float = 1.0,
        classes: Iterable[str] | None = None,
        min_instances: int = 1,
        include_inferred: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = 600.0,
    ) -> Any:
        """Draft a GraphQL configuration from shapes or sampled graph data."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.graphql.draft(
                source=source,
                shapes_graph=shapes_graph,
                graph=graph,
                support=support,
                classes=classes,
                min_instances=min_instances,
                include_inferred=include_inferred,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )


@final
class Jobs(_HandleBase):
    """Async handle over a dataset's background jobs and recurring schedules."""

    async def settings(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """Return the dataset's job settings."""
        return await self._call(
            lambda ds: ds.jobs.settings(), cancel=cancel, timeout=timeout
        )

    async def configure(
        self,
        settings: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Update the dataset's job settings."""
        return await self._call(
            lambda ds: ds.jobs.configure(settings),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def submit(
        self,
        definition: str,
        payload: Any,
        idempotency_key: str,
        *,
        checkpoint: str | None = None,
        inputs: Sequence[Mapping[str, Any]] | None = None,
        message: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Submit a job run with an idempotency key."""
        return await self._call(
            lambda ds: ds.jobs.submit(
                definition,
                payload,
                idempotency_key,
                checkpoint=checkpoint,
                inputs=inputs,
                message=message,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def list(
        self,
        state: str | None = None,
        definition: str | None = None,
        limit: int | None = None,
        cursor: int | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List a page of job runs matching the optional filters."""
        return await self._call(
            lambda ds: ds.jobs.list(
                state=state, definition=definition, limit=limit, cursor=cursor
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def get(
        self,
        run: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return a single job run by identifier, or None if absent."""
        return await self._call(
            lambda ds: ds.jobs.get(run), cancel=cancel, timeout=timeout
        )

    async def cancel(
        self,
        run: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Request cancellation of a job run."""
        return await self._call(
            lambda ds: ds.jobs.cancel(run),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def retry(
        self,
        run: str,
        idempotency_key: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Retry a job run using a new idempotency key."""
        return await self._call(
            lambda ds: ds.jobs.retry(run, idempotency_key),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def claim(
        self,
        definitions: Sequence[str] | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Lease one eligible run of a ``quads`` definition, or return None."""
        return await self._call(
            lambda ds: ds.jobs.claim(definitions),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def renew(
        self,
        run: str,
        token: str,
        *,
        extend_ms: int | None = None,
        expected_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Extend the lease of a claimed run."""
        return await self._call(
            lambda ds: ds.jobs.renew(
                run,
                token,
                extend_ms=extend_ms,
                expected_version=expected_version,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def publish(
        self,
        run: str,
        token: str,
        operation: str,
        *,
        insert: Sequence[str] | None = None,
        delete: Sequence[str] | None = None,
        checkpoint: str | None = None,
        message: str | None = None,
        deliveries: Sequence[Mapping[str, Any]] | None = None,
        expected_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Commit a run's N-Quads, checkpoint and deliveries as one operation."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.jobs.publish(
                run,
                token,
                operation,
                insert=insert,
                delete=delete,
                checkpoint=checkpoint,
                message=message,
                deliveries=deliveries,
                expected_version=expected_version,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def fail(
        self,
        run: str,
        token: str,
        reason: str,
        *,
        transient: bool = False,
        retry_after_ms: int | None = None,
        expected_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """End a leased attempt with a redacted reason."""
        return await self._call(
            lambda ds: ds.jobs.fail(
                run,
                token,
                reason,
                transient=transient,
                retry_after_ms=retry_after_ms,
                expected_version=expected_version,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def resume(
        self,
        runs: Sequence[str] | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Resume selected runs that a restore paused, or report the recovery."""
        return await self._call(
            lambda ds: ds.jobs.resume(runs),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def resolve_delivery(
        self,
        id: str,
        *,
        discard: bool,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Retry or discard a paused or dead-lettered delivery."""
        return await self._call(
            lambda ds: ds.jobs.resolve_delivery(id, discard=discard),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def deliveries(
        self,
        after: str | None = None,
        limit: int | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List recorded job deliveries after an optional cursor."""
        return await self._call(
            lambda ds: ds.jobs.deliveries(after=after, limit=limit),
            cancel=cancel,
            timeout=timeout,
        )

    async def recurring(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """List recurring job definitions."""
        return await self._call(
            lambda ds: ds.jobs.recurring(), cancel=cancel, timeout=timeout
        )

    async def put_recurring(
        self,
        name: str,
        definition: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Create or replace a recurring job definition."""
        return await self._call(
            lambda ds: ds.jobs.put_recurring(name, definition),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def pause_recurring(
        self,
        name: str,
        paused: bool,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Pause or resume a recurring job definition."""
        return await self._call(
            lambda ds: ds.jobs.pause_recurring(name, paused),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete_recurring(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        """Delete a recurring job definition."""
        await self._call(
            lambda ds: ds.jobs.delete_recurring(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class Gate(_HandleBase):
    """Async handle over branch merge gates and recorded gate runs."""

    async def get(
        self,
        branch: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return the required gate suites configured for a branch."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.gate.get(
                branch, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def set(
        self,
        branch: str,
        suites: Sequence[str],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Replace the required gate suites configured for a branch."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.gate.set(
                branch, suites, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def runs(
        self,
        branch: str,
        after: int | None = None,
        limit: int | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List gate runs recorded for a branch."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.gate.runs(
                branch, after=after, limit=limit, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def merge(
        self,
        request: Any,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Perform a gated merge with an explicit override request."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.gate.merge(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class Ontologies(_HandleBase):
    """Async handle over OWL 2 ontology inspection, editing and classification."""

    async def summary(
        self,
        graph: Any = None,
        *,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        inferences: bool = False,
        view: str = "full",
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return a summary of the selected ontology graphs."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.summary(
                graph,
                imports=imports,
                mode=mode,
                at=at,
                inferences=inferences,
                view=view,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def axioms(
        self,
        graph: Any = None,
        *,
        type: str | Sequence[str] | None = None,
        about: Any = None,
        assertions: bool = False,
        limit: int = 100,
        offset: int = 0,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        inferences: bool = False,
        classification: str | None = None,
        el_only: bool = False,
        result_id: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List axioms matching the given filters."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.axioms(
                graph,
                type=type,
                about=about,
                assertions=assertions,
                limit=limit,
                offset=offset,
                imports=imports,
                mode=mode,
                at=at,
                inferences=inferences,
                classification=classification,
                el_only=el_only,
                result_id=result_id,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def entities(
        self,
        graph: Any = None,
        *,
        kind: str | Sequence[str] | None = None,
        limit: int = 100,
        offset: int = 0,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        inferences: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List entities declared in the selected ontology graphs."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.entities(
                graph,
                kind=kind,
                limit=limit,
                offset=offset,
                imports=imports,
                mode=mode,
                at=at,
                inferences=inferences,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def search(
        self,
        q: str,
        graph: Any = None,
        *,
        kind: str | Sequence[str] | None = None,
        lang: str | Sequence[str] | None = None,
        limit: int = 10,
        offset: int = 0,
        fuzzy: bool = True,
        definitions: bool = True,
        imports: bool | Literal["fetch"] = True,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Search ontology entities by label, annotation or identifier."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.search(
                q,
                graph,
                kind=kind,
                lang=lang,
                limit=limit,
                offset=offset,
                fuzzy=fuzzy,
                definitions=definitions,
                imports=imports,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def hierarchy(
        self,
        iri: str | None = None,
        graph: Any = None,
        *,
        kind: str = "class",
        ancestors: bool = False,
        scheme: str | None = None,
        deprecated: bool = True,
        lang: str | Sequence[str] | None = None,
        limit: int = 100,
        offset: int = 0,
        imports: bool | Literal["fetch"] = True,
        at: int | str | None = None,
        inferences: bool = False,
        source_id: str | None = None,
        after: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Browse class, property or concept hierarchy pages."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.hierarchy(
                iri,
                graph,
                kind=kind,
                ancestors=ancestors,
                scheme=scheme,
                deprecated=deprecated,
                lang=lang,
                limit=limit,
                offset=offset,
                imports=imports,
                at=at,
                inferences=inferences,
                source_id=source_id,
                after=after,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def individuals(
        self,
        graph: Any = None,
        *,
        type: str | None = None,
        untyped: bool = False,
        iri: str | None = None,
        after: str | None = None,
        limit: int = 100,
        lang: str | Sequence[str] | None = None,
        imports: bool | Literal["fetch"] = True,
        at: int | str | None = None,
        inferences: bool = False,
        source_id: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List ontology individuals matching the optional type filter."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.individuals(
                graph,
                type=type,
                untyped=untyped,
                iri=iri,
                after=after,
                limit=limit,
                lang=lang,
                imports=imports,
                at=at,
                inferences=inferences,
                source_id=source_id,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def kept_classification(
        self,
        graph: Any = None,
        *,
        part: str = "status",
        about: str | None = None,
        offset: int = 0,
        limit: int = 100,
        result_id: str | None = None,
        lang: str | Sequence[str] | None = None,
        assertions: bool = False,
        el_only: bool = False,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Read a retained ontology classification result or its status."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.kept_classification(
                graph,
                part=part,
                about=about,
                offset=offset,
                limit=limit,
                result_id=result_id,
                lang=lang,
                assertions=assertions,
                el_only=el_only,
                imports=imports,
                mode=mode,
                at=at,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def term(
        self,
        iri: str,
        graph: Any = None,
        *,
        mentions: int = 200,
        incoming: int = 20,
        lang: str | Sequence[str] | None = None,
        imports: bool | Literal["fetch"] = True,
        at: int | str | None = None,
        inferences: bool = False,
        source_id: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return term metadata, mentions and incoming references."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.term(
                iri,
                graph,
                mentions=mentions,
                incoming=incoming,
                lang=lang,
                imports=imports,
                at=at,
                inferences=inferences,
                source_id=source_id,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def entity(
        self,
        iri: Any,
        graph: Any = None,
        *,
        kind: str | None = None,
        assertions: bool = False,
        limit: int = 100,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        inferences: bool = False,
        classification: str | None = None,
        el_only: bool = False,
        result_id: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return axioms and details describing a single ontology entity."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.entity(
                iri,
                graph,
                kind=kind,
                assertions=assertions,
                limit=limit,
                imports=imports,
                mode=mode,
                at=at,
                inferences=inferences,
                classification=classification,
                el_only=el_only,
                result_id=result_id,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def check(
        self,
        graph: Any = None,
        *,
        profiles: str | Sequence[str] | None = None,
        assertions: bool = True,
        max_violations: int | None = None,
        imports: bool | Literal["fetch"] = True,
        mode: str = "lenient",
        at: int | str | None = None,
        inferences: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Check OWL 2 profile conformance for the selected ontology graphs."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.check(
                graph,
                profiles=profiles,
                assertions=assertions,
                max_violations=max_violations,
                imports=imports,
                mode=mode,
                at=at,
                inferences=inferences,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def edit(
        self,
        graph: Any = None,
        *,
        add: Any = None,
        remove: Any = None,
        declare: bool | None = None,
        target: Any = None,
        message: str | None = None,
        imports: bool = True,
        mode: str = "lenient",
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Add or remove axioms in a single ontology commit."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.edit(
                graph,
                add=add,
                remove=remove,
                declare=declare,
                target=target,
                message=message,
                imports=imports,
                mode=mode,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def remove_entity(
        self,
        iri: Any,
        graph: Any = None,
        *,
        message: str | None = None,
        imports: bool = True,
        mode: str = "lenient",
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Remove an entity and its axioms from the ontology."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.remove_entity(
                iri,
                graph,
                message=message,
                imports=imports,
                mode=mode,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def diff(
        self,
        from_commit: int | str,
        to_commit: int | str | None = None,
        graph: Any = None,
        *,
        assertions: bool = False,
        limit: int | None = None,
        imports: bool = True,
        mode: str = "lenient",
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Compute axiom-level differences between two commits."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.diff(
                from_commit,
                to_commit,
                graph,
                assertions=assertions,
                limit=limit,
                imports=imports,
                mode=mode,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def classify(
        self,
        graph: Any = None,
        *,
        assertions: bool = True,
        el_only: bool = False,
        about: Any = None,
        nodes: bool = False,
        limit: int | None = None,
        offset: int | None = None,
        threads: int | None = None,
        target: Any = None,
        message: str | None = None,
        partial: bool = False,
        strict: bool = False,
        expansion: str | None = None,
        projection: str | None = None,
        lang: str | Sequence[str] | None = None,
        imports: bool = True,
        mode: str = "lenient",
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Classify an ontology, optionally writing inferred axioms to target."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.classify(
                graph,
                assertions=assertions,
                el_only=el_only,
                about=about,
                nodes=nodes,
                limit=limit,
                offset=offset,
                threads=threads,
                target=target,
                message=message,
                partial=partial,
                strict=strict,
                expansion=expansion,
                projection=projection,
                lang=lang,
                imports=imports,
                mode=mode,
                at=at,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=target is not None or imports == "fetch",
        )

    async def parse(
        self,
        text: str,
        graph: Any = None,
        *,
        as_: str = "classExpression",
        imports: bool = True,
        mode: str = "lenient",
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Parse an OWL class expression or axiom against the ontology."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.parse(
                text,
                graph,
                as_=as_,
                imports=imports,
                mode=mode,
                at=at,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )

    async def dl_query(
        self,
        expression: Any,
        graph: Any = None,
        *,
        syntax: str | None = None,
        reasoning: str = "auto",
        el_only: bool = False,
        answers: Sequence[str] | None = None,
        limit: int | None = None,
        threads: int | None = None,
        max_derived: int | None = None,
        imports: bool = True,
        mode: str = "lenient",
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Answer a description-logic query over the selected ontology graphs."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.ontology.dl_query(
                expression,
                graph,
                syntax=syntax,
                reasoning=reasoning,
                el_only=el_only,
                answers=answers,
                limit=limit,
                threads=threads,
                max_derived=max_derived,
                imports=imports,
                mode=mode,
                at=at,
                cancel=tok,
                timeout=rem,
            ),
            cancel=cancel,
            timeout=timeout,
            write=imports == "fetch",
        )


@final
class Views(_HandleBase):
    """Async handle over a dataset's incremental materialized views."""

    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """List defined incremental views."""
        return await self._call(
            lambda ds: ds.views.list(), cancel=cancel, timeout=timeout
        )

    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return a view definition and status, or None if absent."""
        return await self._call(
            lambda ds: ds.views.get(name), cancel=cancel, timeout=timeout
        )

    async def put(
        self,
        name: str,
        query: str | None = None,
        *,
        definition: Mapping[str, Any] | None = None,
        principal: str | None = None,
        wait: float | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Create or replace an incremental view."""
        return await self._call(
            lambda ds: ds.views.put(
                name, query, definition=definition, principal=principal, wait=wait
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def delete(
        self,
        name: str,
        *,
        drop_graph: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Delete an incremental view, and optionally the triples a graph view wrote."""
        return await self._call(
            lambda ds: ds.views.delete(name, drop_graph=drop_graph),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def graphs(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """List the graphs that views write or wrote."""
        return await self._call(
            lambda ds: ds.views.graphs(), cancel=cancel, timeout=timeout
        )

    async def declassify_graph(
        self,
        graph: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Remove the mark of a graph that a view wrote without declassify."""
        return await self._call(
            lambda ds: ds.views.declassify_graph(graph),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def rebuild(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None:
        """Schedule a full rebuild of an incremental view."""
        await self._call(
            lambda ds: ds.views.rebuild(name),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def wait_built(
        self,
        name: str,
        timeout: float = 60.0,
        *,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Wait until an incremental view finishes building."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.views.wait_built(
                name, timeout=60.0 if rem is None else rem, cancel=tok
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def read(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Read the current materialized rows of a view."""
        return await self._call(
            lambda ds: ds.views.read(name), cancel=cancel, timeout=timeout
        )

    async def explain(
        self,
        query: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Explain how a query would be maintained as an incremental view."""
        return await self._call(
            lambda ds: ds.views.explain(query), cancel=cancel, timeout=timeout
        )


@final
class GraphOverview(_HandleBase):
    """Async handle over graph overview grouping and faceting queries."""

    async def groups(
        self,
        within: Mapping[str, str] | None = None,
        *,
        by: str | Mapping[str, Any] | None = None,
        limit: int | None = None,
        at: int | str | None = None,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        default_graph: Iterable[Any] | None = None,
        named_graphs: Iterable[Any] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Return grouped counts for the selected graph scope."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.graph.groups(
                within,
                by=by,
                limit=limit,
                at=at,
                base_iri=base_iri,
                prefixes=prefixes,
                default_graph=default_graph,
                named_graphs=named_graphs,
                include_inferred=include_inferred,
                inference=inference,
                timeout=rem,
                max_rows=max_rows,
                max_memory_bytes=max_memory_bytes,
                max_rows_produced=max_rows_produced,
                cancel=tok,
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def facets(
        self,
        within: Mapping[str, Any],
        *,
        facets: Iterable[Mapping[str, Any]] | None = None,
        filters: Iterable[Mapping[str, Any]] | None = None,
        candidates: bool = False,
        at: int | str | None = None,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        default_graph: Iterable[Any] | None = None,
        named_graphs: Iterable[Any] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Return facet counts and optional candidates for the selected graph scope."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.graph.facets(
                within,
                facets=facets,
                filters=filters,
                candidates=candidates,
                at=at,
                base_iri=base_iri,
                prefixes=prefixes,
                default_graph=default_graph,
                named_graphs=named_graphs,
                include_inferred=include_inferred,
                inference=inference,
                timeout=rem,
                max_rows=max_rows,
                max_memory_bytes=max_memory_bytes,
                max_rows_produced=max_rows_produced,
                cancel=tok,
            ),
            cancel=cancel,
            timeout=timeout,
        )


@final
class Forms(_HandleBase):
    """Async handle over shape-driven editing forms."""

    async def model(
        self,
        focus: Any = None,
        *,
        class_: Any = None,
        settings: Mapping[str, Any] | None = None,
        at: int | str | None = None,
        lang: str | None = None,
        writable: bool = True,
        nested: bool = False,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Build a form model for a focus node or target class."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.forms.model(
                focus,
                class_=class_,
                settings=settings,
                at=at,
                lang=lang,
                writable=writable,
                nested=nested,
                timeout=rem,
                cancel=tok,
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def check(
        self,
        change: Mapping[str, Any],
        *,
        settings: Mapping[str, Any] | None = None,
        author: str | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Validate a proposed form change without committing it."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.forms.check(
                change,
                settings=settings,
                author=author,
                timeout=rem,
                cancel=tok,
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def save(
        self,
        change: Mapping[str, Any],
        *,
        settings: Mapping[str, Any] | None = None,
        author: str | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> Any:
        """Validate and commit a form change."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.forms.save(
                change,
                settings=settings,
                author=author,
                timeout=rem,
                cancel=tok,
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )


@final
class AgentMemory(_HandleBase):
    """Async handle over agent memory recall, linking and assertion operations."""

    async def recall(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Recall memory entries matching a structured request."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.agent_memory.recall(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def link_entities(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Link entity mentions against memory records."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.agent_memory.link_entities(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def entity_timeline(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return what was recorded about an entity, in recorded or valid time."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.agent_memory.entity_timeline(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def assert_facts(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Assert new memory facts into the dataset."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.agent_memory.assert_facts(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def shape_template(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Return a memory shape template for the requested kind."""
        return await self._controlled(
            lambda ds, tok, _prog, rem: ds.agent_memory.shape_template(
                request, cancel=tok, timeout=rem
            ),
            cancel=cancel,
            timeout=timeout,
        )


@final
class Evidence(_HandleBase):
    """Async handle over evidence settings, holds, proposals and claim resolution."""

    async def settings(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Any:
        """Return the dataset's evidence settings."""
        return await self._call(
            lambda ds: ds.evidence.settings(), cancel=cancel, timeout=timeout
        )

    async def configure(
        self,
        settings: Mapping[str, Any] | str | bytes,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Update the dataset's evidence settings."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.configure(
                settings, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def detach(
        self,
        graph: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Detach an evidence graph from tracking."""
        return await self._call(
            lambda ds: ds.evidence.detach(graph),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def holds(
        self,
        *,
        on_branch: str | None = None,
        after: str | None = None,
        limit: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """List active evidence holds."""
        return await self._call(
            lambda ds: ds.evidence.holds(
                on_branch=on_branch, after=after, limit=limit
            ),
            cancel=cancel,
            timeout=timeout,
        )

    async def acquire_hold(
        self,
        commits: Sequence[Mapping[str, Any]],
        *,
        id: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Acquire a hold protecting the specified commits."""
        return await self._call(
            lambda ds: ds.evidence.acquire_hold(commits, id=id),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def release_hold(
        self,
        id: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Release an evidence hold by identifier."""
        return await self._call(
            lambda ds: ds.evidence.release_hold(id),
            cancel=cancel,
            timeout=timeout,
            write=True,
        )

    async def project_validity(
        self,
        request: Mapping[str, Any],
        *,
        branch: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Project validity for an evidence request."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.project_validity(
                request, branch=branch, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def resolve(
        self,
        references: Sequence[Mapping[str, Any]] | Mapping[str, Any],
        *,
        branch: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Resolve one or more evidence references."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.resolve(
                references, branch=branch, cancel=tok, progress=prog, timeout=rem
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def propose(
        self,
        proposal: Mapping[str, Any],
        *,
        branch: str | None = None,
        principal: str | None = None,
        author: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Record an evidence proposal."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.propose(
                proposal,
                branch=branch,
                principal=principal,
                author=author,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def review(
        self,
        review: Mapping[str, Any],
        *,
        branch: str | None = None,
        principal: str | None = None,
        author: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Record a review decision for an evidence proposal."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.review(
                review,
                branch=branch,
                principal=principal,
                author=author,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def withdraw(
        self,
        withdrawal: Mapping[str, Any],
        *,
        branch: str | None = None,
        principal: str | None = None,
        author: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Withdraw an evidence proposal."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.withdraw(
                withdrawal,
                branch=branch,
                principal=principal,
                author=author,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
            write=True,
        )

    async def claim_states(
        self,
        policy: str,
        claims: Sequence[str],
        *,
        branch: str | None = None,
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Compute claim states under the named evidence policy."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.claim_states(
                policy,
                claims,
                branch=branch,
                at=at,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def resolve_entities(
        self,
        policy: str,
        entities: Sequence[str],
        *,
        branch: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Resolve entities under the named evidence policy."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.resolve_entities(
                policy,
                entities,
                branch=branch,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

    async def find_dependents(
        self,
        changed: Sequence[str],
        *,
        transitive: bool = False,
        branch: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Any:
        """Find evidence records that depend on the changed identifiers."""
        return await self._controlled(
            lambda ds, tok, prog, rem: ds.evidence.find_dependents(
                changed,
                transitive=transitive,
                branch=branch,
                cancel=tok,
                progress=prog,
                timeout=rem,
            ),
            cancel=cancel,
            progress=progress,
            timeout=timeout,
        )

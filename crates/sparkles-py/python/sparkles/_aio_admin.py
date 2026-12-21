"""Async administration handles over Sparkles' native dataset property handles.

Every call dispatches on the owning Dataset's pinned off-loop worker thread, preserving
loop affinity, owned cancellation tokens, deadline budgets and write-completion rules.
"""

from __future__ import annotations

import builtins
from collections.abc import Callable, Iterable, Mapping
from typing import Any, Protocol, final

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

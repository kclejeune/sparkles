"""Async facade over Sparkles' native query, bulk I/O and administration types."""

import builtins
import os
from collections.abc import AsyncIterator, Callable, Iterable, Mapping, Sequence
from typing import Any, Protocol, TypeVar, final

from . import administration as _admin
from ._inference import EffectiveInference, InferenceOverrides, InferencePolicy
from ._sparkles import (
    Backup,
    BackupRepository,
    BlankNode,
    CancelToken,
    Catalog,
    ChangePage,
    Commit,
    Diff,
    NamedNode,
    PatchStats,
    Quad,
    QuerySolution,
    QuerySolutions,
    QueryTriples,
    ReasonReport,
    ShaclReport,
    ShexReport,
    Snapshot,
    Triple,
    UpdateStats,
    Variable,
    _AggregateErrors,
    _Describe,
    _Format,
    _GraphName,
    _Input,
    _Output,
    _Path,
    _QueryResult,
    _Subject,
    _Term,
)

__all__ = [
    "StoredMappings",
    "Backups",
    "Algorithms",
    "Projections",
    "BatchStream",
    "Branches",
    "Dataset",
    "GeoIndex",
    "GraphCursor",
    "History",
    "Indexes",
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
]

class _DescribeSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.DescribeStatus: ...
    async def set(self, config: _Describe, *, cancel: CancelToken | None = None, timeout: float | None = None) -> None: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> None: ...

class _CompactionSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.CompactionSettings: ...
    async def set(self, config: Mapping[str, Any], *, cancel: CancelToken | None = None, timeout: float | None = None) -> None: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> None: ...

class _QuotaSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.QuotaStatus: ...
    async def set(self, *, max_bytes: int, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.QuotaStatus: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.QuotaStatus: ...

class _AggregateErrorsSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.AggregateErrorsStatus: ...
    async def set(self, mode: _AggregateErrors, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.AggregateErrorsStatus: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.AggregateErrorsStatus: ...

class _ChangeLogSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.ChangeLogSettings: ...
    async def set(self, config: Mapping[str, Any], *, cancel: CancelToken | None = None, timeout: float | None = None) -> None: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.ChangeLogStatus: ...

class _RetentionSetting(Protocol):
    async def get(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.RetentionSettings: ...
    async def set(self, config: Mapping[str, Any] | None = None, *, keep_commits: int | None = None, keep_age: float | None = None, max_bytes: int | None = None, schedules: Sequence[Mapping[str, Any]] | None = None, catalog: Mapping[str, Any] | None = None, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.HistoryStatus: ...
    async def reset(self, *, cancel: CancelToken | None = None, timeout: float | None = None) -> _admin.HistoryStatus: ...

@final
class Snapshots:
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[Snapshot]: ...
    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Snapshot | None: ...
    async def create(
        self,
        name: str,
        *,
        at: int | str | None = None,
        note: str | None = None,
        expires_ms: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Snapshot: ...
    async def delete(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...

@final
class History:
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> _admin.HistoryStatus: ...
    async def commit(
        self,
        reference: int | str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> Commit | None: ...
    async def commits(
        self,
        limit: int = 100,
        *,
        before: int | None = None,
        after: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[Commit]: ...
    async def diff(
        self,
        from_commit: int | str,
        to_commit: int | str | None = None,
        *,
        graph: str | None = None,
        max_quads: int = 0,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Diff: ...
    async def changes(
        self,
        after: int,
        *,
        max_commits: int = 100,
        max_quads: int = 0,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> ChangePage: ...
    async def prune(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int: ...

@final
class Reasoning:
    async def query_setting(self) -> InferencePolicy | None: ...
    async def set_query_setting(self, setting: InferencePolicy | None) -> None: ...
    async def effective(self, *, include_inferred: bool | None = None, inference: InferenceOverrides | None = None) -> EffectiveInference: ...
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
    ) -> ReasonReport: ...
    async def clear(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int: ...
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None: ...

@final
class Validation:
    async def shacl(
        self,
        shapes: str | bytes | None = None,
        *,
        format: _Format | None = None,
        shapes_graph: NamedNode | str | None = None,
        data_graph: NamedNode | str | None = None,
        include_inferred: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> ShaclReport: ...
    async def shex(
        self,
        schema: str,
        shape_map: str,
        *,
        format: str | None = None,
        data_graph: NamedNode | str | None = None,
        include_inferred: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> ShexReport: ...

@final
class Branches:
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[dict[str, Any]]: ...
    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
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
    ) -> dict[str, Any]: ...
    async def update(
        self,
        name: str,
        *,
        protected: bool | None = None,
        note: Any = ...,
        new_name: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def delete(
        self,
        name: str,
        *,
        force: bool = False,
        reparent: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None: ...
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
    ) -> dict[str, Any]: ...

@final
class Schema:
    async def report(
        self, *, graph: str = "default", declared_graph: str | None = None,
        include_inferred: bool = True, at: int | str | None = None,
        limit: int = 1000, cursor: str | None = None, max_entries: int = 100000,
        cancel: CancelToken | None = None, progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> _admin.SchemaReport: ...

@final
class Settings:
    @property
    def describe(self) -> _DescribeSetting: ...
    @property
    def compaction(self) -> _CompactionSetting: ...
    @property
    def retention(self) -> _RetentionSetting: ...
    @property
    def quota(self) -> _QuotaSetting: ...
    @property
    def aggregate_errors(self) -> _AggregateErrorsSetting: ...
    @property
    def change_log(self) -> _ChangeLogSetting: ...

@final
class TextIndex:
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None: ...
    async def enable(
        self,
        config: Mapping[str, Any] | None = None,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def disable(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None: ...
    async def rebuild(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

@final
class GeoIndex:
    async def status(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, Any] | None: ...
    async def enable(
        self,
        config: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def disable(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None: ...
    async def rebuild(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None: ...
    async def wait(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

@final
class VectorIndexes:
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[dict[str, Any]]: ...
    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None: ...
    async def put(
        self,
        name: str,
        config: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def drop(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None: ...
    async def rebuild(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None: ...
    async def wait(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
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
    ) -> dict[str, Any]: ...

@final
class Indexes:
    @property
    def text(self) -> TextIndex: ...
    @property
    def geo(self) -> GeoIndex: ...
    @property
    def vector(self) -> VectorIndexes: ...

@final
class StoredQueries:
    async def list(
        self,
        *,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[dict[str, Any]]: ...
    async def get(
        self,
        name: str,
        *,
        version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None: ...
    async def versions(
        self,
        name: str,
        *,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[dict[str, Any]] | None: ...
    async def put(
        self,
        name: str,
        query: str,
        *,
        parameters: Mapping[str, Mapping[str, Any]] | None = None,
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
    ) -> dict[str, Any]: ...
    async def delete(
        self,
        name: str,
        *,
        if_version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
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
    ) -> _QueryResult: ...
    async def update(
        self,
        name: str,
        params: Mapping[str, Any] | None = None,
        *,
        version: int | None = None,
        owner: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

@final
class PreparedQuery:
    @property
    def kind(self) -> str: ...
    @property
    def text(self) -> str: ...
    @property
    def variables(self) -> list[Variable]: ...
    @property
    def parameters(self) -> list[Variable]: ...
    async def query(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> _QueryResult: ...
    async def select(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QuerySolutions: ...
    async def ask(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> bool: ...
    async def construct(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QueryTriples: ...
    async def select_cursor(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
        batch_rows: int = 4096,
        batch_bytes: int = 1048576,
        allow_materialization: bool = True,
    ) -> QueryCursor: ...
    async def graph_cursor(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
        batch_rows: int = 4096,
        batch_bytes: int = 1048576,
        allow_materialization: bool = True,
    ) -> GraphCursor: ...
    async def cursor(
        self,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        *,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
        batch_rows: int = 4096,
        batch_bytes: int = 1048576,
        allow_materialization: bool = True,
    ) -> QueryCursor | GraphCursor: ...

@final
class Dataset:
    def __init__(
        self,
        path: _Path | None = None,
        *,
        union_default_graph: bool = False,
        group_commit: bool = True,
    ) -> None: ...
    @classmethod
    async def from_catalog(cls, catalog: Catalog, name: str) -> Dataset: ...
    @property
    def closed(self) -> bool: ...
    async def __aenter__(self) -> Dataset: ...
    async def __aexit__(self, *_args: object) -> bool: ...
    async def aclose(self) -> None: ...
    async def prepare(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> PreparedQuery: ...
    async def query(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> _QueryResult: ...
    async def select(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QuerySolutions: ...
    async def ask(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> bool: ...
    async def construct(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QueryTriples: ...
    async def update(
        self,
        update: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        aggregate_errors: _AggregateErrors | None = None,
    ) -> UpdateStats: ...
    async def load(
        self,
        input: _Input | None = None,
        format: _Format | None = None,
        *,
        path: _Path | None = None,
        base_iri: str | None = None,
        to_graph: NamedNode | str | None = None,
        compression: str | None = None,
        lenient: bool = False,
        mapping: _Path | None = None,
        template: _Path | None = None,
        key: str | None = None,
        parse_mode: str = "auto",
        auto_buffer_bytes: int | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def load_files(
        self,
        paths: Iterable[_Path],
        *,
        to_graph: NamedNode | str | None = None,
        parse_mode: str = "auto",
        auto_buffer_bytes: int | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def dump(
        self,
        output: _Output | None = None,
        format: _Format | None = None,
        *,
        from_graph: _GraphName | str | None = None,
        compression: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        max_bytes: int | None = None,
    ) -> bytes | None: ...
    async def replace(
        self,
        input: _Input | None = None,
        *,
        format: _Format | None = None,
        path: _Path | None = None,
        target: _GraphName | str | None = None,
        base_iri: str | None = None,
        compression: str | None = None,
        lenient: bool = False,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def apply_patch(
        self,
        data: str | bytes,
        binary: bool = False,
        *,
        message: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> PatchStats: ...
    async def add(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def remove(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def extend(
        self,
        quads: Iterable[Quad | Triple],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def contains(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def quad_cursor(
        self, subject: _Subject | None = None, predicate: NamedNode | None = None,
        object: _Term | None = None, graph_name: _GraphName | str | None = None, *,
        batch_rows: int = 1024, batch_bytes: int = 1048576,
        cancel: CancelToken | None = None, timeout: float | None = None,
    ) -> BatchStream[Quad]: ...
    async def probe_cursor(
        self, quads: Iterable[Quad | Triple], *, batch_rows: int = 1024, batch_bytes: int = 1048576,
        cancel: CancelToken | None = None, timeout: float | None = None,
    ) -> BatchStream[bool]: ...
    async def contains_all(
        self,
        quads: Iterable[Quad | Triple],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[bool]: ...
    async def count(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> int: ...
    async def named_graphs(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> list[NamedNode | BlankNode]: ...
    async def quads_for_pattern(
        self,
        subject: _Subject | None = None,
        predicate: NamedNode | None = None,
        object: _Term | None = None,
        graph_name: _GraphName | str | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[Quad]: ...
    async def clear_graph(
        self,
        graph_name: _GraphName | str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def clear(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None: ...
    async def prefixes(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> dict[str, str]: ...
    async def set_prefix(
        self,
        prefix: str,
        iri: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None: ...
    async def remove_prefix(
        self,
        prefix: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def head_commit(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Commit: ...
    async def compact(
        self,
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def backup(
        self,
        directory: _Path,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> str: ...
    async def clone_to_memory(self, *, at: int | str | None = None, graphs: Iterable[str] | None = None, inferences: str = "copy", cancel: CancelToken | None = None, progress: Callable[[float, str], None] | None = None, timeout: float | None = None) -> Dataset: ...
    async def clone_to(
        self,
        directory: _Path,
        *,
        at: int | str | None = None,
        graphs: Iterable[str] | None = None,
        inferences: str = "copy",
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def stats(
        self,
        *,
        at: int | str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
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
    ) -> _admin.Explanation: ...
    async def clear_cache(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> None: ...
    async def run_mapping(
        self,
        text: str,
        *,
        kind: str | None = None,
        sources: Mapping[str, str | os.PathLike[str]] | None = None,
        connections: Mapping[str, str] | None = None,
        directory: str | os.PathLike[str] | None = None,
        base: str | None = None,
        graph: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    @property
    def algorithms(self) -> Algorithms: ...
    @property
    def mappings(self) -> StoredMappings: ...
    def backups(self, repository: BackupRepository) -> Backups: ...
    @property
    def snapshots(self) -> Snapshots: ...
    @property
    def history(self) -> History: ...
    @property
    def reasoning(self) -> Reasoning: ...
    @property
    def validation(self) -> Validation: ...
    @property
    def branches(self) -> Branches: ...
    @property
    def schema(self) -> Schema: ...
    @property
    def settings(self) -> Settings: ...
    @property
    def indexes(self) -> Indexes: ...
    @property
    def queries(self) -> StoredQueries: ...
    async def select_cursor(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
        batch_rows: int = 4096,
        batch_bytes: int = 1048576,
        allow_materialization: bool = True,
    ) -> QueryCursor: ...
    async def graph_cursor(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        at: int | str | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
        batch_rows: int = 4096,
        batch_bytes: int = 1048576,
        allow_materialization: bool = True,
    ) -> GraphCursor: ...
    def transaction(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> Transaction: ...

_T = TypeVar("_T")

class BatchStream(AsyncIterator[_T]):
    def __init__(self, worker: Any, token: CancelToken, native: Any, rows: int, size: int, deadline: float | None) -> None: ...
    def __aiter__(self) -> BatchStream[_T]: ...
    async def __anext__(self) -> _T: ...
    async def __aenter__(self) -> BatchStream[_T]: ...
    async def __aexit__(self, *_args: object) -> bool: ...
    async def aclose(self) -> None: ...

@final
class QueryCursor(AsyncIterator[QuerySolution]):
    @property
    def variables(self) -> list[Variable]: ...
    @property
    def status(self) -> str: ...
    def __aiter__(self) -> QueryCursor: ...
    async def __anext__(self) -> QuerySolution: ...
    async def __aenter__(self) -> QueryCursor: ...
    async def __aexit__(self, *_args: object) -> bool: ...
    async def aclose(self) -> None: ...
    async def stats(self) -> _admin.CursorStats: ...
    async def serialize(self, output: _Output | None = None, format: str | None = None, *, partial: bool = False) -> bytes | None: ...
    async def plan(self) -> _admin.CursorPlan: ...

@final
class GraphCursor(AsyncIterator[Quad]):
    @property
    def status(self) -> str: ...
    def __aiter__(self) -> GraphCursor: ...
    async def __anext__(self) -> Quad: ...
    async def __aenter__(self) -> GraphCursor: ...
    async def __aexit__(self, *_args: object) -> bool: ...
    async def aclose(self) -> None: ...
    async def stats(self) -> _admin.CursorStats: ...
    async def serialize(self, output: _Output | None = None, format: str | None = None, *, partial: bool = False) -> bytes | None: ...
    async def plan(self) -> _admin.CursorPlan: ...

@final
class Transaction:
    async def algorithm_stats(
        self,
        request: Mapping[str, Any],
        *,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_memory_bytes: int | None = None,
        cancel: CancelToken | None = None,
    ) -> dict[str, Any]: ...
    def __init__(
        self,
        dataset: Dataset,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> None: ...
    async def __aenter__(self) -> Transaction: ...
    async def __aexit__(
        self, exc_type: type[BaseException] | None, *_args: object
    ) -> bool: ...
    async def commit(self) -> None: ...
    async def rollback(self) -> None: ...
    async def aclose(self) -> None: ...
    async def query(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> _QueryResult: ...
    async def select(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QuerySolutions: ...
    async def ask(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> bool: ...
    async def construct(
        self,
        query: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        bindings: Mapping[str | Variable, _Term | Sequence[_Term]] | None = None,
        default_graph: Iterable[NamedNode | str] | None = None,
        named_graphs: Iterable[NamedNode | str] | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        describe: _Describe | None = None,
        aggregate_errors: _AggregateErrors | None = None,
        no_cache: bool = False,
    ) -> QueryTriples: ...
    async def update(
        self,
        update: str,
        *,
        base_iri: str | None = None,
        prefixes: Mapping[str, str] | None = None,
        timeout: float | None = None,
        max_rows: int | None = None,
        max_memory_bytes: int | None = None,
        max_rows_produced: int | None = None,
        cancel: CancelToken | None = None,
        aggregate_errors: _AggregateErrors | None = None,
    ) -> UpdateStats: ...
    async def add(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def remove(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def extend(
        self,
        quads: Iterable[Quad | Triple],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> int: ...
    async def contains(
        self,
        quad: Quad | Triple,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def quads_for_pattern(
        self,
        subject: _Subject | None = None,
        predicate: NamedNode | None = None,
        object: _Term | None = None,
        graph_name: _GraphName | str | None = None,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> list[Quad]: ...

@final
class Projections:
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> builtins.list[dict[str, Any]]: ...
    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None: ...
    async def put(
        self,
        name: str,
        definition: Mapping[str, Any],
        *,
        author: str | None = None,
        if_revision: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def delete(
        self,
        name: str,
        *,
        if_revision: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...

@final
class Algorithms:
    @property
    def projections(self) -> Projections: ...
    async def query_text(
        self,
        request: Mapping[str, Any],
        *,
        summary: bool = False,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> str: ...
    async def run(
        self,
        request: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
        **options: Any,
    ) -> _QueryResult: ...
    async def stats(
        self,
        request: Mapping[str, Any],
        *,
        at: int | str | None = None,
        include_inferred: bool | None = None,
        inference: InferenceOverrides | None = None,
        timeout: float | None = None,
        max_memory_bytes: int | None = None,
        cancel: CancelToken | None = None,
    ) -> dict[str, Any]: ...
    async def run_write(
        self,
        request: Mapping[str, Any],
        *,
        author: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

@final
class Backups:
    def __init__(self, owner: Dataset, repository: BackupRepository) -> None: ...
    async def create(
        self,
        name: str | None = None,
        *,
        note: str | None = None,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> Backup: ...
    async def list(
        self,
        *,
        policy: str | None = None,
        limit: int | None = None,
        before: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[Backup]: ...
    async def get(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None: ...
    async def delete(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def verify(
        self,
        name: str,
        *,
        level: str = "exists",
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def restore_to_dir(
        self,
        name: str,
        directory: _Path,
        *,
        identity: str = "auto",
        check: str = "quick",
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def run_policy(
        self,
        policy: Mapping[str, Any],
        *,
        cancel: CancelToken | None = None,
        progress: Callable[[float, str], None] | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

@final
class StoredMappings:
    async def list(
        self, *, cancel: CancelToken | None = None, timeout: float | None = None
    ) -> builtins.list[dict[str, Any]]: ...
    async def get(
        self,
        name: str,
        *,
        version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any] | None: ...
    async def versions(
        self,
        name: str,
        *,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> builtins.list[dict[str, Any]] | None: ...
    async def put(
        self,
        name: str,
        text: str,
        *,
        kind: str | None = None,
        description: str | None = None,
        author: str | None = None,
        message: str | None = None,
        if_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...
    async def delete(
        self,
        name: str,
        *,
        if_version: int | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> bool: ...
    async def run(
        self,
        name: str,
        *,
        version: int | None = None,
        sources: Mapping[str, str | os.PathLike[str]] | None = None,
        connections: Mapping[str, str] | None = None,
        directory: str | os.PathLike[str] | None = None,
        base: str | None = None,
        replace: bool = False,
        author: str | None = None,
        message: str | None = None,
        cancel: CancelToken | None = None,
        timeout: float | None = None,
    ) -> dict[str, Any]: ...

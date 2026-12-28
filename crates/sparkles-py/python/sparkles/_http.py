"""Transport and operation implementations used by the generated HTTP facade."""

from __future__ import annotations

import asyncio
import http.client as http
import json
import math
import secrets
import socket
import threading
from collections.abc import Callable
from contextvars import ContextVar
from dataclasses import dataclass
from typing import Any, ClassVar, Generic, TypeVar, cast
from urllib.parse import quote, urlencode, urlsplit

from . import administration as admin
from ._aio_common import _finish
from ._aio_worker import _cancel_count, _consume_new_cancellations, _owned_wait, _settle
from ._errors import InvalidInputError, UnsupportedError
from ._http_protocol import (
    GRAPH,
    JSON,
    PREVIEW,
    PREVIEW_STATUS,
    RECEIPT,
    RESULTS,
    HttpError,
    Preview,
    Receipt,
    UnknownWriteOutcome,
    document,
    header,
    media_type,
    preview,
    receipt,
    refusal,
    require,
    unsigned,
)
from ._sparkles import Quad, QuerySolution, Variable, _HttpRows

_T = TypeVar("_T")
_BAD_REPLY = (
    ValueError,
    KeyError,
    TypeError,
    AttributeError,
    RecursionError,
    OSError,
    http.HTTPException,
)


@dataclass(frozen=True)
class Capabilities:
    operations: frozenset[str]
    query_options: frozenset[str]
    update_preview: bool
    upload_preview: bool


@dataclass(frozen=True)
class QueryOptions:
    at: int | str | None = None
    timeout: float | None = None
    max_rows: int | None = None
    streaming: bool = False
    aggregate_errors: str | None = None
    max_rows_produced: int | None = None
    memory_mb: int | None = None
    max_result_mb: int | None = None
    no_cache: bool = False
    describe: str | None = None
    describe_labels: bool | None = None
    describe_reifiers: bool | None = None
    describe_max_triples: int | None = None
    describe_max_depth: int | None = None

    def params(self) -> dict[str, str]:
        if self.timeout is not None and (
            not math.isfinite(self.timeout) or self.timeout <= 0
        ):
            raise InvalidInputError("timeout must be finite and positive")
        for limit in (
            self.max_rows,
            self.max_rows_produced,
            self.memory_mb,
            self.max_result_mb,
            self.describe_max_triples,
            self.describe_max_depth,
        ):
            if limit is not None:
                unsigned(limit)
        if self.aggregate_errors not in (None, "jena", "spec", "sparkles"):
            raise UnsupportedError("unknown aggregate error mode")
        return {
            key: str(value).lower() if isinstance(value, bool) else str(value)
            for key, value in (
                ("at", self.at),
                ("timeout", self.timeout),
                ("max-rows", self.max_rows),
                ("max-rows-produced", self.max_rows_produced),
                ("memory-mb", self.memory_mb),
                ("max-result-mb", self.max_result_mb),
                ("nocache", "true" if self.no_cache else None),
                ("describe", self.describe),
                ("describe-labels", self.describe_labels),
                ("describe-reifiers", self.describe_reifiers),
                ("describe-max-triples", self.describe_max_triples),
                ("describe-max-depth", self.describe_max_depth),
                ("execution", "streaming" if self.streaming else None),
                ("aggregate-errors", self.aggregate_errors),
            )
            if value is not None
        }


_DEFAULT_OPTIONS = QueryOptions()


@dataclass(frozen=True)
class DatasetStats:
    name: str
    commit: int
    quads: int
    terms: int


@dataclass(frozen=True)
class Branch:
    name: str
    head: int
    protected: bool


class _Abort:
    """Interrupt a blocking read without closing another request's socket."""

    def __init__(self) -> None:
        self.cancelled = threading.Event()
        self.sock: socket.socket | None = None

    def stop(self) -> None:
        self.cancelled.set()
        sock = self.sock
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


_current: ContextVar[_Abort | None] = ContextVar("sparkles_http", default=None)


class _Response:
    def __init__(self, owner: _Client, abort: _Abort, connection: http.HTTPConnection):
        self.owner, self.abort, self.connection = owner, abort, connection
        self.response: http.HTTPResponse | None = None

    def read(self, size: int) -> bytes:
        # HTTPResponse.read(size) may wait for the next batch. Return available
        # bytes now and distinguish a truncated fixed-length stream from EOF.
        response = self.response
        if response is None:
            raise HttpError("closed response")
        data = response.read1(size)
        if not data:
            if self.owner.closed:
                raise HttpError("dataset closed")
            if self.abort.cancelled.is_set():
                raise HttpError("response cancelled")
            if response.length:
                raise HttpError("incomplete HTTP response")
        return data

    def close(self) -> None:
        with self.owner._lock:
            self.owner._active.discard(self)
        try:
            if self.response is not None:
                self.response.close()
        finally:
            self.connection.close()


class Rows(Generic[_T]):
    """A single-pass response. Use a context manager when stopping early."""

    def __init__(self, wire: _Response, graph: bool):
        self._wire = wire
        self._parser: _HttpRows | None = _HttpRows(wire, graph)
        self.variables: list[Variable] = self._parser.variables
        self._failed = False

    @property
    def closed(self) -> bool:
        return self._parser is None or self._wire.owner.closed

    def __enter__(self) -> Rows[_T]:
        return self

    def __exit__(self, *_args: object) -> None:
        self.close()

    def __iter__(self) -> Rows[_T]:
        return self

    def __next__(self) -> _T:
        if self._failed:
            raise HttpError("result stream failed")
        if self._parser is None:
            raise StopIteration
        try:
            if self._wire.owner.closed:
                raise HttpError("dataset closed")
            return cast(_T, next(self._parser))
        except StopIteration:
            self.close()
            raise
        except BaseException:
            self._failed = True
            self.close()
            raise

    def close(self) -> None:
        self._parser = None
        self._wire.close()


async def _run(
    function: Callable[[], _T], *, write: bool = False, abort: _Abort | None = None
) -> _T:
    caller = asyncio.current_task()
    baseline = _cancel_count(caller)
    operation = abort or _Abort()
    mark = _current.set(operation)
    try:
        task = asyncio.create_task(asyncio.to_thread(function))
    finally:
        _current.reset(mark)
    try:
        return await _owned_wait(task)
    except asyncio.CancelledError as cancelled:
        # Once sent, settle the write and return its verified outcome even if
        # cancellation raced the response. Reads can be interrupted immediately.
        if write:
            operation.cancelled.set()
            outcome = await _settle(task, operation.cancelled.set)
            _consume_new_cancellations(caller, baseline)
            return outcome
        operation.stop()
        try:
            result = await _settle(task, operation.stop)
            if isinstance(result, Rows):
                result.close()
        except BaseException as error:
            raise cancelled from error
        raise


class AsyncRows(Generic[_T]):
    def __init__(self, rows: Rows[_T]):
        self._rows = rows
        self.variables = rows.variables
        self._busy = False

    @property
    def closed(self) -> bool:
        return self._rows.closed

    async def __aenter__(self) -> AsyncRows[_T]:
        return self

    async def __aexit__(self, *_args: object) -> None:
        await self.aclose()

    def __aiter__(self) -> AsyncRows[_T]:
        return self

    async def __anext__(self) -> _T:
        if self._busy:
            raise InvalidInputError("a result fetch is in progress")
        self._busy = True
        try:
            item = await _run(
                lambda: next(self._rows, None), abort=self._rows._wire.abort
            )
            if item is None:
                raise StopAsyncIteration
            return item
        except asyncio.CancelledError:
            await self.aclose()
            raise
        finally:
            self._busy = False

    async def aclose(self) -> None:
        self._rows._wire.abort.stop()
        await _finish(asyncio.create_task(asyncio.to_thread(self._rows.close)))


class _Client:
    routes: ClassVar[dict[str, tuple[str, str]]]
    _setting_kinds: ClassVar[dict[str, str]]

    def __init__(
        self,
        url: str,
        dataset: str,
        *,
        branch: str = "main",
        token: str | None = None,
        timeout: float = 30,
        write_retries: int = 0,
    ):
        endpoint = urlsplit(url)
        if (
            endpoint.scheme not in ("http", "https")
            or not endpoint.hostname
            or endpoint.username is not None
            or endpoint.query
            or endpoint.fragment
        ):
            raise InvalidInputError("expected an HTTP(S) server base URL")
        if (
            token
            and endpoint.scheme != "https"
            and endpoint.hostname not in ("localhost", "127.0.0.1", "::1")
        ):
            raise InvalidInputError("a bearer token requires HTTPS outside loopback")
        if (
            not math.isfinite(timeout)
            or timeout <= 0
            or type(write_retries) is not int
            or write_retries < 0
        ):
            raise InvalidInputError("invalid timeout or retry count")
        for name in (dataset, branch):
            if not name or name in (".", "..") or any(c in name for c in "/@?#\\"):
                raise InvalidInputError("expected one dataset or branch name")
        self._url = endpoint
        self._token, self._timeout, self._retries = token, timeout, write_retries
        self._dataset, self._branch = dataset, branch
        self._target = quote(dataset, safe="") + (
            "@" + quote(branch, safe="") if branch != "main" else ""
        )
        self._active: set[_Response] = set()
        self._identity: tuple[str, str | None] | None = None
        self._lock = threading.Lock()
        self.closed = False
        self._capabilities: Capabilities | None = None
        self._params: dict[str, set[str]] = {}

    def close(self) -> None:
        with self._lock:
            self.closed = True
            active = list(self._active)
        for wire in active:
            wire.abort.stop()
            wire.close()

    def __exit__(self, *_args: object) -> None:
        self.close()

    def _open(
        self,
        operation: str,
        params: dict[str, str],
        body: bytes | None,
        content: str | None,
        accept: str,
    ) -> _Response:
        method, path = self.routes[operation]
        target = self._target
        if operation in self._setting_kinds:
            path = path.replace("{kind}", self._setting_kinds[operation])
        if self._branch != "main" and path.startswith("/api/v1/datasets/{ds}/"):
            target = quote(self._dataset, safe="")
            if operation in ("upload", "explainPost"):
                params = {**params, "branch": self._branch}
            elif operation != "listBranches":
                raise UnsupportedError(
                    "this administration route requires the owning dataset"
                )
        path = self._url.path.rstrip("/") + path.replace("{ds}", target)
        if params:
            path += "?" + urlencode(params)
        headers = {"Accept": accept}
        if params.get("dryRun") == "true":
            headers["Sparkles-Dry-Run"] = "true"
        if content:
            headers["Content-Type"] = content
        if self._token:
            headers["Authorization"] = "Bearer " + self._token
        cls = (
            http.HTTPSConnection if self._url.scheme == "https" else http.HTTPConnection
        )
        connection = cls(self._url.netloc, timeout=self._timeout)
        abort = _current.get() or _Abort()
        if abort.cancelled.is_set():
            raise asyncio.CancelledError
        wire = _Response(self, abort, connection)
        with self._lock:
            if self.closed:
                raise InvalidInputError("dataset is closed")
            self._active.add(wire)
        try:
            # http.client sends once and has no redirect handler or implicit retries.
            connection.connect()
            connection.auto_open = False
            abort.sock = connection.sock
            if abort.cancelled.is_set():
                raise asyncio.CancelledError
            connection.request(method, path, body, headers)
            wire.response = connection.getresponse()
            return wire
        except BaseException:
            wire.close()
            raise

    def _json(
        self,
        operation: str,
        params: dict[str, str] | None = None,
        body: bytes | None = None,
        content: str | None = None,
        accept: str = JSON,
    ) -> dict[str, Any]:
        wire = self._open(operation, params or {}, body, content, accept)
        try:
            response = wire.response
            assert response is not None
            if response.status != 200:
                raise HttpError(
                    f"{operation} returned HTTP {response.status}", response.status
                )
            require(media_type(response) in (JSON, RESULTS, RECEIPT), "response type")
            return document(response)
        finally:
            wire.close()

    def _discover(self) -> Capabilities:
        if self.closed:
            raise InvalidInputError("dataset is closed")
        if self._capabilities is not None:
            return self._capabilities
        try:
            spec = self._json("openapiJson")
            paths = spec["paths"]
            definitions = spec.get("components", {}).get("parameters", {})
            advertised = False
            upload_header = False
            params: dict[str, set[str]] = {}
            for operation, (method, path) in self.routes.items():
                entry = paths.get(path, {}).get(method.lower())
                if not isinstance(entry, dict):
                    continue
                if kind := self._setting_kinds.get(operation):
                    kinds = entry.get("x-sparkles-kinds")
                    if not isinstance(kinds, dict) or kind not in kinds:
                        continue
                fields = set()
                for field in entry.get("parameters", []):
                    if "$ref" in field:
                        field = definitions[field["$ref"].split("/")[-1]]
                    if (
                        operation == "upload"
                        and field.get("in") == "header"
                        and field.get("name") == "Sparkles-Dry-Run"
                    ):
                        upload_header = True
                    if field.get("in") == "query":
                        fields.add(field["name"])
                params[operation] = fields
                if operation == "update":
                    content = entry.get("requestBody", {}).get("content", {})
                    advertised = isinstance(content.get(PREVIEW), dict)
            self._params = params
            self._capabilities = Capabilities(
                frozenset(params),
                frozenset(params.get("sparqlQueryPost", ())),
                advertised,
                upload_header and "dryRun" in params.get("upload", ()),
            )
            return self._capabilities
        except (KeyError, TypeError, ValueError, AttributeError, HttpError) as error:
            raise UnsupportedError("cannot verify the server's capabilities") from error

    def _require(self, operation: str, params: dict[str, str]) -> None:
        capabilities = self._discover()
        if (
            operation not in capabilities.operations
            or params.keys() - self._params[operation]
        ):
            raise UnsupportedError(
                f"server does not advertise {operation} with these options"
            )

    def _query(self, text: str, options: QueryOptions, graph: bool) -> Rows[Any]:
        params = options.params()
        if params:
            self._require("sparqlQueryPost", params)
        accept = GRAPH if graph else RESULTS
        wire = self._open(
            "sparqlQueryPost", params, text.encode(), "application/sparql-query", accept
        )
        try:
            response = wire.response
            assert response is not None
            if response.status != 200 or media_type(response) != accept:
                raise HttpError("unexpected query response", response.status)
            length = header(response, "Content-Length")
            transfer = header(response, "Transfer-Encoding")
            if not (
                (response.chunked and length is None)
                or (
                    transfer is None
                    and length is not None
                    and length.isdecimal()
                    and response.length is not None
                )
            ):
                raise HttpError("invalid query response framing", response.status)
            return Rows(wire, graph)
        except ValueError as error:
            wire.close()
            raise HttpError("invalid query response headers") from error
        except BaseException:
            wire.close()
            raise

    def _verify_target(
        self, response: http.HTTPResponse, result: Receipt | Preview
    ) -> None:
        # Keep a renamed/recreated target from silently replacing an earlier preview.
        branch_id = result.document.get(
            "branchId", header(response, "Sparkles-Branch-Id")
        )
        if self._branch == "main":
            branch_id = result.dataset_id
        with self._lock:
            if self._identity is not None:
                owner, previous = self._identity
                require(
                    owner == result.dataset_id and previous in (None, branch_id),
                    "target changed",
                )
            self._identity = (result.dataset_id, branch_id)

    def _mutation(
        self,
        operation: str,
        params: dict[str, str],
        content: str,
        payload: bytes,
        dry: bool = False,
    ) -> Receipt | Preview:
        self._require(operation, params)
        for attempt in range(self._retries + 1):
            status = None
            try:
                wire = self._open(
                    operation, params, payload, content, JSON if dry else RECEIPT
                )
                try:
                    response = wire.response
                    assert response is not None
                    status = response.status
                    if dry and status not in PREVIEW_STATUS.values():
                        raise HttpError("preview refused", status)
                    require(
                        media_type(response)
                        in (JSON, RECEIPT, "application/problem+json"),
                        "media type",
                    )
                    data = document(
                        response, 65536 if not dry and status >= 300 else 16 << 20
                    )
                    if dry or 200 <= status < 300:
                        require(
                            media_type(response) != "application/problem+json",
                            "success media type",
                        )
                        decode = preview if dry else receipt
                        result = decode(
                            response, data, self._dataset, self._branch, operation
                        )
                        self._verify_target(response, result)
                        return result
                    require(
                        refusal(response, data, self._dataset, self._branch),
                        "unverified refusal",
                    )
                    delay = header(response, "Retry-After")
                    if (
                        attempt == self._retries
                        or delay is None
                        or not delay.isdecimal()
                        or int(delay) > 60
                    ):
                        raise HttpError("write explicitly refused", status)
                finally:
                    wire.close()
            except _BAD_REPLY as error:
                if dry:
                    raise HttpError("unverified preview", status) from error
                raise UnknownWriteOutcome(
                    "cannot verify write outcome", status
                ) from error
            abort = _current.get() or _Abort()
            if abort.cancelled.wait(int(delay)):
                raise asyncio.CancelledError
        raise AssertionError("unreachable")

    def _op_capabilities(self) -> Capabilities:
        return self._discover()

    def _op_select(
        self, query: str, *, options: QueryOptions = _DEFAULT_OPTIONS
    ) -> Rows[QuerySolution]:
        return self._query(query, options, False)

    def _op_construct(
        self, query: str, *, options: QueryOptions = _DEFAULT_OPTIONS
    ) -> Rows[Quad]:
        return self._query(query, options, True)

    def _op_ask(self, query: str, *, options: QueryOptions = _DEFAULT_OPTIONS) -> bool:
        params = options.params()
        if options.streaming:
            raise UnsupportedError("ASK has no stream of rows")
        if params:
            self._require("sparqlQueryPost", params)
        result = self._json(
            "sparqlQueryPost",
            params,
            query.encode(),
            "application/sparql-query",
            RESULTS,
        )
        if type(result.get("boolean")) is not bool:
            raise HttpError("expected an ASK result")
        return result["boolean"]

    def _op_update(self, update: str) -> Receipt:
        return cast(
            Receipt,
            self._mutation(
                "update",
                {"receipt": "true"},
                "application/sparql-update",
                update.encode(),
            ),
        )

    def _op_preview_update(self, update: str, *, changes: int | None = None) -> Preview:
        if not self._discover().update_preview:
            raise UnsupportedError("server does not advertise safe update previews")
        params = self._preview_options(changes)
        # A legacy form handler must never find an update parameter in the body.
        payload = json.dumps({"previewUpdate": update}).replace("&", r"\u0026").encode()
        return cast(Preview, self._mutation("update", params, PREVIEW, payload, True))

    @staticmethod
    def _preview_options(changes: int | None) -> dict[str, str]:
        params = {}
        if changes is not None:
            if type(changes) is not int or not 0 <= changes <= 10000:
                raise InvalidInputError("changes must be between 0 and 10000")
            params["changes"] = str(changes)
        return params

    def _op_upload(
        self, data: bytes, *, filename: str = "data.nt", graph: str | None = None
    ) -> Receipt:
        return cast(Receipt, self._upload(data, filename, graph, {"receipt": "true"}))

    def _op_preview_upload(
        self,
        data: bytes,
        *,
        filename: str = "data.nt",
        graph: str | None = None,
        changes: int | None = None,
    ) -> Preview:
        if not self._discover().upload_preview:
            raise UnsupportedError("server does not advertise upload previews")
        params = self._preview_options(changes)
        params["dryRun"] = "true"
        return cast(Preview, self._upload(data, filename, graph, params))

    def _upload(
        self, data: bytes, filename: str, graph: str | None, params: dict[str, str]
    ) -> Receipt | Preview:
        if (
            not filename
            or not filename.isascii()
            or any(not (c.isalnum() or c in "-_.") for c in filename)
        ):
            raise InvalidInputError("expected an ASCII file name without a path")
        boundary = secrets.token_hex(24)
        body = (
            (
                f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{filename}"\r\n'
                "Content-Type: application/octet-stream\r\n\r\n"
            ).encode()
            + data
            + f"\r\n--{boundary}--\r\n".encode()
        )
        if graph is not None:
            params["graph"] = graph
        return self._mutation(
            "upload",
            params,
            f"multipart/form-data; boundary={boundary}",
            body,
            "dryRun" in params,
        )

    def _op_stats(self) -> DatasetStats:
        body = self._json("getDatasetStats")
        return DatasetStats(
            body["name"],
            unsigned(body["commit"]),
            unsigned(body["quads"]),
            unsigned(body["terms"]),
        )

    def _op_explain(self, query: str) -> admin.PlanNode:
        return self._json(
            "explainPost", {}, query.encode(), "application/sparql-query"
        )["plan"]

    def _op_schema(self) -> admin.SchemaReport:
        return cast(admin.SchemaReport, self._json("getSchema"))

    def _op_branches(self) -> list[Branch]:
        return [
            Branch(b["name"], unsigned(b["head"]), b["protected"])
            for b in self._json("listBranches")["branches"]
        ]

    def _op_quota(self) -> admin.QuotaStatus:
        return cast(admin.QuotaStatus, self._json("getQuota"))

    def _op_set_quota(self, max_bytes: int) -> admin.QuotaStatus:
        return self._change_quota("setQuota", unsigned(max_bytes))

    def _op_reset_quota(self) -> admin.QuotaStatus:
        return self._change_quota("deleteQuota", None)

    def _change_quota(self, operation: str, maximum: int | None) -> admin.QuotaStatus:
        if self._branch != "main":
            raise UnsupportedError("storage quotas apply to the owning dataset")
        self._require(operation, {})
        body = None if maximum is None else json.dumps({"maxBytes": maximum}).encode()
        try:
            wire = self._open(operation, {}, body, JSON, JSON)
            try:
                response = wire.response
                assert response is not None
                require(
                    response.status == 200 and media_type(response) == JSON,
                    "quota response",
                )
                result = document(response)
                require(
                    result["dataset"] == self._dataset
                    and not result.keys()
                    & {"error", "errors", "code", "retryable", "committed"}
                    and header(response, "Location") is None,
                    "quota dataset",
                )
                require(
                    not result.keys()
                    & {"dryRun", "wouldCommit", "outcome", "writeOutcome"}
                    and header(response, "Sparkles-Dry-Run") is None
                    and header(response, "Sparkles-Dry-Run-Outcome") is None,
                    "quota write",
                )
                require(
                    result["source"] == ("default" if maximum is None else "dataset"),
                    "quota source",
                )
                expected = (
                    result["defaultMaxBytes"] if maximum is None else maximum or None
                )
                require(result["maxBytes"] == expected, "quota value")
                unsigned(result["usedBytes"])
                for key in ("maxBytes", "defaultMaxBytes"):
                    if result[key] is not None:
                        unsigned(result[key])
                return cast(admin.QuotaStatus, result)
            finally:
                wire.close()
        except _BAD_REPLY as error:
            raise UnknownWriteOutcome("cannot verify quota change") from error

    def _op_describe_settings(self) -> admin.DescribeStatus:
        return cast(admin.DescribeStatus, self._json("getDescribe"))

    def _op_aggregate_errors(self) -> admin.AggregateErrorsStatus:
        return cast(admin.AggregateErrorsStatus, self._json("getAggregateErrors"))

    def _op_history(self) -> admin.HistoryStatus:
        return cast(admin.HistoryStatus, self._json("getHistory"))


class _AsyncClient:
    def __init__(
        self,
        url: str,
        dataset: str,
        *,
        branch: str = "main",
        token: str | None = None,
        timeout: float = 30,
        write_retries: int = 0,
    ):
        from .http import Dataset

        self._sync = Dataset(
            url,
            dataset,
            branch=branch,
            token=token,
            timeout=timeout,
            write_retries=write_retries,
        )

    @property
    def closed(self) -> bool:
        return self._sync.closed

    async def aclose(self) -> None:
        await _finish(asyncio.create_task(asyncio.to_thread(self._sync.close)))

    async def __aexit__(self, *_args: object) -> None:
        await self.aclose()

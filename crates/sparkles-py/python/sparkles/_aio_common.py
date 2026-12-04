"""Native token, deadline, progress and cleanup helpers for the async facade."""

from __future__ import annotations

import asyncio
import math
import threading
import time
from collections.abc import Callable
from typing import Any, TypeVar

from ._aio_worker import _owned_wait, _settle
from ._errors import InvalidInputError, QueryTimeoutError
from ._sparkles import CancelToken

_T = TypeVar("_T")


def _token(caller: CancelToken | None = None) -> CancelToken:
    token = CancelToken()
    return token if caller is None else token._with_cancel(caller)


def _deadline(options: dict[str, Any], parent: float | None = None) -> float | None:
    seconds = options.get("timeout")
    if seconds is None:
        return parent
    seconds = float(seconds)
    if not math.isfinite(seconds) or seconds < 0:
        raise InvalidInputError("timeout must be finite and nonnegative")
    deadline = time.monotonic() + seconds
    if not math.isfinite(deadline):
        raise InvalidInputError("timeout is too large")
    return deadline if parent is None else min(deadline, parent)


def _remaining(deadline: float | None) -> float | None:
    if deadline is None:
        return None
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise QueryTimeoutError("operation timed out before native dispatch")
    return remaining


def _options(
    options: dict[str, Any], token: CancelToken, deadline: float | None
) -> dict[str, Any]:
    result = dict(options, cancel=token)
    if deadline is not None:
        result["timeout"] = _remaining(deadline)
    return result


class _ProgressBridge:
    """Latest-only coalescing progress callback marshaled onto the bound event loop."""

    def __init__(
        self,
        loop: asyncio.AbstractEventLoop,
        callback: Callable[[float, str], None] | None,
    ) -> None:
        self._loop = loop
        self._callback = callback
        self._lock = threading.Lock()
        self._latest: tuple[float, str] | None = None
        self._scheduled = False
        self._closed = False
        self._last = 0.0
        if callback is not None and not callable(callback):
            raise TypeError("progress must be callable")

    @property
    def callback(self) -> Callable[[float, str], None] | None:
        return None if self._callback is None else self._report

    def _report(self, fraction: float, message: str) -> None:
        with self._lock:
            if self._closed:
                return
            value = (
                max(self._last, min(1.0, float(fraction)))
                if math.isfinite(fraction)
                else self._last
            )
            self._last = value
            self._latest = (value, str(message))
            if self._scheduled:
                return
            self._scheduled = True
        try:
            self._loop.call_soon_threadsafe(self._deliver)
        except RuntimeError:
            with self._lock:
                self._scheduled = False

    def _deliver(self) -> None:
        with self._lock:
            self._scheduled = False
            if self._closed or self._latest is None:
                return
            fraction, message = self._latest
            self._latest = None
        cb = self._callback
        if cb is not None:
            try:
                cb(fraction, message)
            except Exception:  # noqa: BLE001
                # A failing progress consumer must never break native work or cleanup.
                pass

    def close(self) -> None:
        with self._lock:
            self._closed = True
            self._latest = None


async def _finish(task: asyncio.Future[_T]) -> _T:
    """Explicit close keeps owning its cleanup even if its waiter is cancelled."""
    try:
        return await _owned_wait(task)
    except asyncio.CancelledError as cancelled:
        try:
            await _settle(task, lambda: None)
        except BaseException as error:
            raise cancelled from error
        raise

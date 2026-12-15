"""Work queues on the async client: `client.queue(name, ...)`."""

from __future__ import annotations

import asyncio
import logging
from datetime import datetime, timedelta
from typing import (
    TYPE_CHECKING,
    Any,
    AsyncIterator,
    Awaitable,
    Callable,
    Dict,
    Mapping,
    Optional,
    Tuple,
    Union,
)

import httpx

from allsource_client import _queue_core as core
from allsource_client._queue_core import QueueEnqueued, QueuePage, QueueRow, SweepResult
from allsource_client.queue import SharedState
from allsource_client.types import LeaseLost, NotModified, ViewInfo

if TYPE_CHECKING:
    from allsource_client.async_client import AllSourceAsyncClient

log = logging.getLogger("allsource_client.queue")

_WATCH_POLL_SECONDS = 1.0
_WATCH_MIN_SECONDS = 0.05


class AsyncSharedWatch:
    """One held `changes` request per queue per client; every waiting loop takes its answer."""

    def __init__(self) -> None:
        self._inflight: Optional[asyncio.Future[httpx.Response]] = None

    async def call(self, send: Callable[[], Awaitable[httpx.Response]]) -> httpx.Response:
        if self._inflight is not None:
            return await asyncio.shield(self._inflight)
        future: asyncio.Future[httpx.Response] = asyncio.get_running_loop().create_future()
        self._inflight = future
        try:
            response = await send()
        except BaseException as exc:
            self._inflight = None
            future.set_exception(exc if isinstance(exc, Exception) else httpx.ReadError("long-poll ended"))
            future.exception()
            raise
        self._inflight = None
        future.set_result(response)
        return response


async def _real_sleep(delay: timedelta) -> None:
    await asyncio.sleep(delay.total_seconds())


class AsyncQueue:
    """A work queue over one view and one entity per item. Build it with `client.queue(...)`."""

    def __init__(self, client: AllSourceAsyncClient, name: str, **options: Any) -> None:
        core.validate_name(name)
        core_kwargs, driver = core.core_options(options)
        self._client = client
        self._shared: SharedState = client._queue_shared(name)
        self._core = core.QueueCore(name, shared=self._shared, **core_kwargs)
        self._sleep: Callable[[timedelta], Awaitable[None]] = driver["sleep"] or _real_sleep

    @property
    def name(self) -> str:
        return self._core.name

    @property
    def lanes(self) -> Tuple[str, ...]:
        return tuple(self._core.lanes)

    async def ensure_view(self) -> None:
        """Check that the view `queue_<name>` exists with this SDK's definition.

        Defines it on `404` when `define_view` is on; never replaces a stored
        definition. A different one raises `QueueDefinitionMismatch`, a missing
        one with `define_view` off raises `ViewNotDefined`. The first success is
        cached for every queue on this client with this name, which `enqueue`
        and `work` also check.
        """
        await self._handle(core.EnsureView())

    # --- Effects ---

    def _locks(self) -> Tuple[asyncio.Lock, AsyncSharedWatch]:
        if self._shared.async_lock is None:
            self._shared.async_lock = asyncio.Lock()
            self._shared.async_watch = AsyncSharedWatch()
        lock: asyncio.Lock = self._shared.async_lock
        watch: AsyncSharedWatch = self._shared.async_watch
        return lock, watch

    async def _handle(self, effect: core.Effect) -> Any:
        lock, watch = self._locks()
        if isinstance(effect, core.Send):
            request = effect.request
            if effect.shared:
                return await watch.call(lambda: self._client._send_queue(request))
            return await self._client._send_queue(request)
        if isinstance(effect, core.Sleep):
            await self._sleep(effect.delay)
            return None
        if isinstance(effect, core.EnsureView):
            async with lock:
                if not self._shared.view_ok:
                    await self._run(self._core.ensure_view())
            return None
        raise TypeError(f"unexpected queue effect {effect!r}")

    async def _run(self, op: core.Op) -> Any:
        value: Any = None
        error: Optional[Exception] = None
        while True:
            try:
                effect = op.throw(error) if error is not None else op.send(value)
            except StopIteration as done:
                return done.value
            value, error = None, None
            try:
                value = await self._handle(effect)
            except Exception as exc:
                error = exc

    # --- Operations ---

    async def enqueue(
        self,
        *,
        lane: Optional[str] = None,
        rank: Optional[int] = None,
        ref: Optional[str] = None,
        data: Optional[Mapping[str, Any]] = None,
    ) -> QueueEnqueued:
        """Append `enqueued` for a new item; `data` is read back lazily by `AsyncJob.data()`."""
        result: QueueEnqueued = await self._run(self._core.enqueue(lane, rank, ref, data))
        return result

    async def list(
        self,
        *,
        lane: str,
        after: Optional[str] = None,
        limit: Optional[int] = None,
        if_none_match: Optional[str] = None,
    ) -> Union[QueuePage, NotModified]:
        """One page of a lane's open items, or `NotModified` when `if_none_match` still matches."""
        result: Union[QueuePage, NotModified] = await self._run(
            self._core.list(lane, after, limit, if_none_match)
        )
        return result

    async def sweep(self, *, now: Optional[datetime] = None) -> SweepResult:
        """Append `expired` for every open item past `max_age` that no live lease holds."""
        result: SweepResult = await self._run(self._core.sweep(now))
        return result

    async def dismiss(self, item: QueueRow, *, reason: Optional[str] = None) -> None:
        """Close an open item; `item` is a row from `list()`."""
        await self._run(self._core.dismiss(item, reason))

    async def migrate_view(self, expected_generation: int) -> ViewInfo:
        """Replace a stored view with this SDK's definition if it is still at `expected_generation`."""
        result: ViewInfo = await self._run(self._core.migrate_view(expected_generation))
        return result

    async def work(
        self, *, worker: str, stop: Optional[asyncio.Event] = None
    ) -> AsyncIterator[AsyncJob]:
        """Claim and yield jobs until `stop` is set; long-polls when nothing is claimable.

        While a yielded job is in the caller's hands it is extended every `lease / 2`.
        Asking for the next job stops that; a job that was not settled stays claimed
        until its lease lapses.
        """
        op = self._core.work(worker)
        value: Any = None
        error: Optional[Exception] = None
        try:
            while True:
                try:
                    effect = op.throw(error) if error is not None else op.send(value)
                except StopIteration:
                    return
                value, error = None, None
                if isinstance(effect, core.Deliver):
                    job = AsyncJob(self, effect.job)
                    job._watch()
                    try:
                        yield job
                    finally:
                        job._unwatch()
                    async with job._lock:
                        failure = job._state.extend_error
                    if failure is not None:
                        raise failure
                    continue
                if isinstance(effect, core.Send) and stop is not None and stop.is_set():
                    return
                try:
                    value = await self._handle(effect)
                except Exception as exc:
                    error = exc
        finally:
            op.close()


class AsyncJob:
    """A claimed item. Exactly one of `complete`, `fail` and `release` settles it."""

    def __init__(self, queue: AsyncQueue, state: core.JobState) -> None:
        self._queue = queue
        self._core = queue._core
        self._state = state
        self._lock = asyncio.Lock()
        self._stop = asyncio.Event()
        self._flushing = False
        self._tasks: "set[asyncio.Task[None]]" = set()

    @property
    def id(self) -> str:
        return self._state.id

    @property
    def entity_id(self) -> str:
        return self._state.entity_id

    @property
    def version(self) -> int:
        return self._state.version

    @property
    def attempt(self) -> int:
        return self._state.attempt

    @property
    def worker(self) -> str:
        return self._state.worker

    @property
    def lease_until(self) -> datetime:
        return self._state.lease_until

    @property
    def row(self) -> QueueRow:
        return self._state.row

    async def data(self) -> Optional[Dict[str, Any]]:
        """The item's `data`, read once from its `enqueued` event and cached."""
        async with self._lock:
            result: Optional[Dict[str, Any]] = await self._queue._run(self._core.job_data(self._state))
            return result

    async def complete(
        self, *, ref: Optional[str] = None, data: Optional[Mapping[str, Any]] = None
    ) -> None:
        async with self._lock:
            await self._queue._run(self._core.complete(self._state, ref, data))

    async def fail(self, *, reason: str, retry: bool = True) -> None:
        """`retry_scheduled` with backoff while attempts remain and `retry`, else `dead_lettered`."""
        async with self._lock:
            await self._queue._run(self._core.fail(self._state, reason, retry))

    async def release(self) -> None:
        async with self._lock:
            await self._queue._run(self._core.release(self._state))

    async def extend(self, *, lease: Optional[timedelta] = None) -> None:
        """Renew the lease; a no-op within `lease / 2` of the last claim or extend."""
        async with self._lock:
            await self._queue._run(self._core.extend(self._state, lease))

    async def progress(self, data: Mapping[str, Any]) -> None:
        """Report progress: sent at most once a minute, the latest value winning, never raised."""
        async with self._lock:
            body = self._core.progress_offer(self._state, data)
            if body is not None:
                await self._queue._run(self._core.send_progress(body))
            elif self._core.progress_due(self._state) is not None and not self._flushing:
                self._flushing = True
                self._spawn(self._flush())

    def _spawn(self, coro: Awaitable[None]) -> None:
        task: asyncio.Task[None] = asyncio.ensure_future(coro)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    async def _flush(self) -> None:
        while True:
            async with self._lock:
                due = self._core.progress_due(self._state)
                if due is None:
                    self._flushing = False
                    return
            delay = due - self._core.now()
            if delay > timedelta(0):
                await self._queue._sleep(delay)
            async with self._lock:
                body = self._core.progress_flush(self._state)
                if body is not None:
                    await self._queue._run(self._core.send_progress(body))

    def _watch(self) -> None:
        self._spawn(self._auto_extend())

    def _unwatch(self) -> None:
        self._stop.set()

    async def _pause(self, seconds: float) -> None:
        try:
            await asyncio.wait_for(self._stop.wait(), seconds)
        except asyncio.TimeoutError:
            pass

    async def _auto_extend(self) -> None:
        while not self._stop.is_set():
            due = self._core.extend_due(self._state)
            if due is None:
                return
            remaining = (due - self._core.now()).total_seconds()
            if remaining > 0:
                await self._pause(min(_WATCH_POLL_SECONDS, max(_WATCH_MIN_SECONDS, remaining)))
                continue
            async with self._lock:
                if self._stop.is_set():
                    return
                try:
                    await self._queue._run(self._core.extend(self._state))
                except LeaseLost:
                    return
                except Exception as err:
                    log.warning("%s: auto-extend failed: %s", self._state.entity_id, err)
                    self._core.extend_failed(self._state, err)

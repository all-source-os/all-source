"""Work queues on the synchronous client: `client.queue(name, ...)`."""

from __future__ import annotations

import logging
import threading
import time
from datetime import datetime, timedelta
from typing import TYPE_CHECKING, Any, Callable, Dict, Iterator, Mapping, Optional, Tuple, Union

import httpx

from allsource_client import _queue_core as core
from allsource_client._queue_core import QueueEnqueued, QueuePage, QueueRow, SweepResult
from allsource_client.types import LeaseLost, NotModified, ViewInfo

if TYPE_CHECKING:
    from allsource_client.client import AllSourceClient

log = logging.getLogger("allsource_client.queue")

_WATCH_POLL_SECONDS = 1.0
_WATCH_MIN_SECONDS = 0.05


class SharedWatch:
    """One held `changes` request per queue per client; every waiting loop takes its answer."""

    def __init__(self) -> None:
        self._cond = threading.Condition()
        self._busy = False
        self._round = 0
        self._result: Tuple[Optional[httpx.Response], Optional[Exception]] = (None, None)

    def call(self, send: Callable[[], httpx.Response]) -> httpx.Response:
        with self._cond:
            if self._busy:
                waiting_for = self._round
                while self._round == waiting_for:
                    self._cond.wait()
                response, error = self._result
                if error is not None:
                    raise error
                assert response is not None
                return response
            self._busy = True
        answer: Optional[httpx.Response] = None
        failure: Optional[BaseException] = None
        try:
            answer = send()
        except BaseException as exc:
            failure = exc
        with self._cond:
            shared_error: Optional[Exception] = None
            if failure is not None:
                shared_error = failure if isinstance(failure, Exception) else httpx.ReadError("long-poll ended")
            self._busy = False
            self._round += 1
            self._result = (answer, shared_error)
            self._cond.notify_all()
        if failure is not None:
            raise failure
        assert answer is not None
        return answer


class SharedState:
    """Per client, per queue name: whether view info was settled, and the shared long-poll."""

    def __init__(self) -> None:
        self.view_ok = False
        self.lock = threading.Lock()
        self.watch = SharedWatch()
        self.async_lock: Any = None
        self.async_watch: Any = None


def _real_sleep(delay: timedelta) -> None:
    time.sleep(delay.total_seconds())


class Queue:
    """A work queue over one view and one entity per item. Build it with `client.queue(...)`."""

    def __init__(self, client: AllSourceClient, name: str, **options: Any) -> None:
        core.validate_name(name)
        core_kwargs, driver = core.core_options(options)
        self._client = client
        self._shared: SharedState = client._queue_shared(name)
        self._core = core.QueueCore(name, shared=self._shared, **core_kwargs)
        self._sleep: Callable[[timedelta], None] = driver["sleep"] or _real_sleep

    @property
    def name(self) -> str:
        return self._core.name

    @property
    def lanes(self) -> Tuple[str, ...]:
        return tuple(self._core.lanes)

    def ensure_view(self) -> None:
        """Check that the view `queue_<name>` exists with this SDK's definition.

        Defines it on `404` when `define_view` is on; never replaces a stored
        definition. A different one raises `QueueDefinitionMismatch`, a missing
        one with `define_view` off raises `ViewNotDefined`. The first success is
        cached for every queue on this client with this name, which `enqueue`
        and `work` also check.
        """
        self._handle(core.EnsureView())

    # --- Effects ---

    def _handle(self, effect: core.Effect) -> Any:
        if isinstance(effect, core.Send):
            request = effect.request
            if effect.shared:
                return self._shared.watch.call(lambda: self._client._send_queue(request))
            return self._client._send_queue(request)
        if isinstance(effect, core.Sleep):
            self._sleep(effect.delay)
            return None
        if isinstance(effect, core.EnsureView):
            with self._shared.lock:
                if not self._shared.view_ok:
                    self._run(self._core.ensure_view())
            return None
        raise TypeError(f"unexpected queue effect {effect!r}")

    def _run(self, op: core.Op) -> Any:
        value: Any = None
        error: Optional[Exception] = None
        while True:
            try:
                effect = op.throw(error) if error is not None else op.send(value)
            except StopIteration as done:
                return done.value
            value, error = None, None
            try:
                value = self._handle(effect)
            except Exception as exc:
                error = exc

    # --- Operations ---

    def enqueue(
        self,
        *,
        lane: Optional[str] = None,
        rank: Optional[int] = None,
        ref: Optional[str] = None,
        data: Optional[Mapping[str, Any]] = None,
    ) -> QueueEnqueued:
        """Append `enqueued` for a new item; `data` is read back lazily by `Job.data()`."""
        result: QueueEnqueued = self._run(self._core.enqueue(lane, rank, ref, data))
        return result

    def list(
        self,
        *,
        lane: str,
        after: Optional[str] = None,
        limit: Optional[int] = None,
        if_none_match: Optional[str] = None,
    ) -> Union[QueuePage, NotModified]:
        """One page of a lane's open items, or `NotModified` when `if_none_match` still matches."""
        result: Union[QueuePage, NotModified] = self._run(
            self._core.list(lane, after, limit, if_none_match)
        )
        return result

    def sweep(self, *, now: Optional[datetime] = None) -> SweepResult:
        """Append `expired` for every open item past `max_age` that no live lease holds."""
        result: SweepResult = self._run(self._core.sweep(now))
        return result

    def dismiss(self, item: QueueRow, *, reason: Optional[str] = None) -> None:
        """Close an open item; `item` is a row from `list()`."""
        self._run(self._core.dismiss(item, reason))

    def migrate_view(self, expected_generation: int) -> ViewInfo:
        """Replace a stored view with this SDK's definition if it is still at `expected_generation`."""
        result: ViewInfo = self._run(self._core.migrate_view(expected_generation))
        return result

    def work(self, *, worker: str, stop: Optional[threading.Event] = None) -> Iterator[Job]:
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
                    job = Job(self, effect.job)
                    job._watch()
                    try:
                        yield job
                    finally:
                        job._unwatch()
                    with job._lock:
                        failure = job._state.extend_error
                    if failure is not None:
                        raise failure
                    continue
                if isinstance(effect, core.Send) and stop is not None and stop.is_set():
                    return
                try:
                    value = self._handle(effect)
                except Exception as exc:
                    error = exc
        finally:
            op.close()


class Job:
    """A claimed item. Exactly one of `complete`, `fail` and `release` settles it."""

    def __init__(self, queue: Queue, state: core.JobState) -> None:
        self._queue = queue
        self._core = queue._core
        self._state = state
        self._lock = threading.RLock()
        self._stop = threading.Event()
        self._flushing = False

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

    def data(self) -> Optional[Dict[str, Any]]:
        """The item's `data`, read once from its `enqueued` event and cached."""
        with self._lock:
            result: Optional[Dict[str, Any]] = self._queue._run(self._core.job_data(self._state))
            return result

    def complete(self, *, ref: Optional[str] = None, data: Optional[Mapping[str, Any]] = None) -> None:
        with self._lock:
            self._queue._run(self._core.complete(self._state, ref, data))

    def fail(self, *, reason: str, retry: bool = True) -> None:
        """`retry_scheduled` with backoff while attempts remain and `retry`, else `dead_lettered`."""
        with self._lock:
            self._queue._run(self._core.fail(self._state, reason, retry))

    def release(self) -> None:
        with self._lock:
            self._queue._run(self._core.release(self._state))

    def extend(self, *, lease: Optional[timedelta] = None) -> None:
        """Renew the lease; a no-op within `lease / 2` of the last claim or extend."""
        with self._lock:
            self._queue._run(self._core.extend(self._state, lease))

    def progress(self, data: Mapping[str, Any]) -> None:
        """Report progress: sent at most once a minute, the latest value winning, never raised."""
        with self._lock:
            body = self._core.progress_offer(self._state, data)
            if body is not None:
                self._queue._run(self._core.send_progress(body))
            elif self._core.progress_due(self._state) is not None and not self._flushing:
                self._flushing = True
                threading.Thread(target=self._flush, daemon=True).start()

    def _flush(self) -> None:
        while True:
            with self._lock:
                due = self._core.progress_due(self._state)
                if due is None:
                    self._flushing = False
                    return
            delay = due - self._core.now()
            if delay > timedelta(0):
                self._queue._sleep(delay)
            with self._lock:
                body = self._core.progress_flush(self._state)
                if body is not None:
                    self._queue._run(self._core.send_progress(body))

    def _watch(self) -> None:
        threading.Thread(target=self._auto_extend, daemon=True).start()

    def _unwatch(self) -> None:
        self._stop.set()

    def _auto_extend(self) -> None:
        while not self._stop.is_set():
            due = self._core.extend_due(self._state)
            if due is None:
                return
            remaining = (due - self._core.now()).total_seconds()
            if remaining > 0:
                self._stop.wait(min(_WATCH_POLL_SECONDS, max(_WATCH_MIN_SECONDS, remaining)))
                continue
            with self._lock:
                if self._stop.is_set():
                    return
                try:
                    self._queue._run(self._core.extend(self._state))
                except LeaseLost:
                    return
                except Exception as err:
                    log.warning("%s: auto-extend failed: %s", self._state.entity_id, err)
                    self._core.extend_failed(self._state, err)

"""Projection workers: long-lived read models fed by Core's event stream.

A worker registers a durable consumer, subscribes over WebSocket, runs the
reducer once per event in WAL order, and checkpoints the replay position, so a
restart replays only what came after the last checkpoint. With
`state_flush_entities` it also upserts its state into the Core read model named
after the worker, where other processes read it without running the reducer.

`AsyncProjectionWorker` runs on the event loop; `ProjectionWorker` runs on a
background thread. Both need the `ws` extra.
"""

from __future__ import annotations

import asyncio
import json
import logging
import threading
import time
from typing import (
    TYPE_CHECKING,
    Any,
    AsyncIterable,
    Awaitable,
    Callable,
    Dict,
    Generic,
    Iterable,
    List,
    Optional,
    Sequence,
    Tuple,
    TypeVar,
    Union,
)

from allsource_client.types import Event, FeedCursor, ReadModelCommit, ReadModelPage, VersionConflictError
from allsource_client.ws import (
    EventStreamClient,
    Lagged,
    ReplayComplete,
    StreamedEvent,
    StreamItem,
    StreamMode,
    SyncEventStreamClient,
)

if TYPE_CHECKING:
    from allsource_client.async_client import AllSourceAsyncClient
    from allsource_client.client import AllSourceClient

S = TypeVar("S")

Reducer = Callable[[S, Event], S]
"""Returns the state after `event`. Raising aborts the worker."""

StateFlusher = Callable[[S], Sequence[Tuple[str, Any]]]
"""Maps state to `(entity_id, state)` rows to upsert. Keep it cheap."""

log = logging.getLogger("allsource_client.projection_worker")

COMMIT_MAX_CHANGES = 500
COMMIT_MAX_BYTES = 192 * 1024
BACKOFF_BASE = 0.1
BACKOFF_MAX = 30.0

_FLUSH = "flush"
_CHECKPOINT = "checkpoint"
Action = Tuple[str, int]


def commit_chunks(entries: Sequence[Tuple[str, Any]]) -> List[Sequence[Tuple[str, Any]]]:
    """Split `entries` into slices that each fit one read-model commit (500 changes, 192 KiB)."""
    chunks: List[Sequence[Tuple[str, Any]]] = []
    start = 0
    size_so_far = 0
    for i, (key, value) in enumerate(entries):
        size = len(key) + len(json.dumps(value, separators=(",", ":"))) + 8
        if i > start and (i - start >= COMMIT_MAX_CHANGES or size_so_far + size > COMMIT_MAX_BYTES):
            chunks.append(entries[start:i])
            start = i
            size_so_far = 0
        size_so_far += size
    if start < len(entries):
        chunks.append(entries[start:])
    return chunks


def _commit(page: ReadModelPage, head: FeedCursor, chunk: Sequence[Tuple[str, Any]]) -> ReadModelCommit:
    reset = page.checkpoint is not None and page.checkpoint.epoch != head.epoch
    return ReadModelCommit(
        expected_revision=page.revision,
        checkpoint=head,
        changes={key: state for key, state in chunk},
        reset=reset,
    )


def upsert_read_model_rows(client: AllSourceClient, name: str, entries: Sequence[Tuple[str, Any]]) -> None:
    """Upsert `entries` into the read model `name`.

    The checkpoint is the feed head read before the first commit; a model last
    committed in an older epoch is reset first. A version conflict re-reads the
    revision and retries that commit once.
    """
    model = client.read_model(name)
    head = client.feed(limit=1).head
    for chunk in commit_chunks(entries):
        retried = False
        while True:
            page = model.page(limit=1)
            try:
                model.commit(_commit(page, head, chunk))
                break
            except VersionConflictError:
                if retried:
                    raise
                retried = True


async def async_upsert_read_model_rows(
    client: AllSourceAsyncClient, name: str, entries: Sequence[Tuple[str, Any]]
) -> None:
    """`upsert_read_model_rows` on the async client."""
    model = client.read_model(name)
    head = (await client.feed(limit=1)).head
    for chunk in commit_chunks(entries):
        retried = False
        while True:
            page = await model.page(limit=1)
            try:
                await model.commit(_commit(page, head, chunk))
                break
            except VersionConflictError:
                if retried:
                    raise
                retried = True


def _row(page: ReadModelPage, key: str) -> Optional[Any]:
    return page.rows.get(key)


class _Worker(Generic[S]):
    """Reducer, per-entity dedup and the state every connection shares."""

    def __init__(
        self,
        name: str,
        reducer: Reducer[S],
        initial_state: S,
        event_types: Sequence[str],
        checkpoint_interval: int,
        state_flush_entities: Optional[StateFlusher[S]],
        state_flush_every: Optional[int],
        state_flush_interval: float,
    ) -> None:
        if not name:
            raise ValueError("a projection worker requires a name")
        if not callable(reducer):
            raise ValueError("a projection worker requires a reducer")
        self.name = name
        self.reducer = reducer
        self.state = initial_state
        self.event_types = list(event_types)
        self.checkpoint_interval = max(checkpoint_interval, 1)
        self.flusher = state_flush_entities
        self.flush_every = max(state_flush_every, 1) if state_flush_every is not None else None
        self.flush_interval = state_flush_interval
        self.last_version: Dict[str, int] = {}
        self.position = 0
        self.caught_up = False

    def apply(self, streamed: StreamedEvent) -> bool:
        """Run the reducer unless the entity already saw this version; True when it ran."""
        entity_id = streamed.event.entity_id
        version = streamed.event.version or 0
        last = self.last_version.get(entity_id)
        if last is not None and 0 < version <= last:
            return False
        self.state = self.reducer(self.state, streamed.event)
        if version > 0:
            self.last_version[entity_id] = version
        return True

    def flush_entries(self) -> Sequence[Tuple[str, Any]]:
        return self.flusher(self.state) if self.flusher is not None else ()


class _Connection:
    """Checkpoint and flush counters for one subscription."""

    def __init__(self, worker: _Worker[Any]) -> None:
        self.worker = worker
        self.since_checkpoint = 0
        self.since_flush = 0
        self.last_replay_position: Optional[int] = None

    def on_item(self, item: StreamItem) -> List[Action]:
        """Apply `item`; the flushes and checkpoints it calls for, in order. Reducer errors propagate."""
        worker = self.worker
        actions: List[Action] = []
        if isinstance(item, StreamedEvent):
            if not worker.apply(item) or item.mode is not StreamMode.REPLAY:
                return actions
            if item.position is not None:
                self.last_replay_position = item.position
                worker.position = item.position
            self.since_checkpoint += 1
            self.since_flush += 1
            if worker.flush_every is not None and self.since_flush >= worker.flush_every:
                actions.append((_FLUSH, 0))
                self.since_flush = 0
            if self.since_checkpoint >= worker.checkpoint_interval and self.last_replay_position is not None:
                actions.append((_CHECKPOINT, self.last_replay_position))
        elif isinstance(item, ReplayComplete):
            actions.append((_FLUSH, 0))
            self.since_flush = 0
            if self.last_replay_position is not None:
                actions.append((_CHECKPOINT, self.last_replay_position))
            log.info("worker %s: replay complete (%d replayed), entering live mode", worker.name, item.replayed)
            worker.caught_up = True
        elif isinstance(item, Lagged):
            log.warning("worker %s: server broadcast lagged, %d events missed", worker.name, item.missed)
        return actions

    def checkpointed(self) -> None:
        self.since_checkpoint = 0


def _backoff(attempt: int) -> float:
    return float(min(BACKOFF_BASE * 2 ** (attempt - 1), BACKOFF_MAX))


# --- Async ---


class AsyncProjectionWorker(Generic[S]):
    """A projection worker on the event loop, bound to an `AllSourceAsyncClient`.

    `reducer(state, event)` returns the next state and runs once per event in
    WAL order; an event whose `version` is at or below the last one applied for
    its entity is skipped. The replay position is checkpointed every
    `checkpoint_interval` replay events and at `replay_complete`. With
    `state_flush_entities`, state is upserted into the read model named after
    the worker every `state_flush_interval` seconds, every `state_flush_every`
    replay events, at `replay_complete` and on stop; the name must then be 1..64
    of `[A-Za-z0-9_-]` and not start with `view_`. A failed flush is logged and
    retried next time; rows the flusher stops returning are not deleted.
    """

    def __init__(
        self,
        client: AllSourceAsyncClient,
        *,
        name: str,
        reducer: Reducer[S],
        initial_state: S,
        event_types: Sequence[str] = (),
        checkpoint_interval: int = 100,
        state_flush_entities: Optional[StateFlusher[S]] = None,
        state_flush_every: Optional[int] = None,
        state_flush_interval: float = 5.0,
    ) -> None:
        self._client = client
        self._worker = _Worker(
            name,
            reducer,
            initial_state,
            event_types,
            checkpoint_interval,
            state_flush_entities,
            state_flush_every,
            state_flush_interval,
        )

    @property
    def name(self) -> str:
        return self._worker.name

    @property
    def state(self) -> S:
        return self._worker.state

    async def _flush(self) -> None:
        entries = self._worker.flush_entries()
        if not entries:
            return
        try:
            await async_upsert_read_model_rows(self._client, self.name, entries)
        except Exception:
            log.exception("worker %s: state flush failed, will retry next interval", self.name)

    async def _act(self, actions: List[Action], connection: _Connection) -> None:
        for kind, position in actions:
            if kind == _FLUSH:
                await self._flush()
            else:
                await self._client.save_checkpoint(self.name, position)
                connection.checkpointed()

    async def run_with_stream(self, stream: AsyncIterable[StreamItem]) -> None:
        """Apply every item of `stream`, checkpointing and flushing as configured, then flush."""
        connection = _Connection(self._worker)
        async for item in stream:
            await self._act(connection.on_item(item), connection)
        await self._flush()

    async def start(self, stream_client: Optional[EventStreamClient] = None) -> AsyncProjectionHandle[S]:
        """Register the consumer and run the worker in a task; reconnects with backoff."""
        await self._client.register_consumer(self.name, self._worker.event_types)
        if stream_client is None:
            stream_client = EventStreamClient(
                self._client._base_url,
                credential_provider=_as_provider(self._client._credential),
            )
        handle: AsyncProjectionHandle[S] = AsyncProjectionHandle(self)
        handle._task = asyncio.ensure_future(self._run_forever(stream_client, handle))
        return handle

    async def _run_forever(self, stream_client: EventStreamClient, handle: AsyncProjectionHandle[S]) -> None:
        attempt = 0
        while not handle._stop.is_set():
            self._worker.caught_up = False
            try:
                stream = await stream_client.connect(self.name, self._worker.event_types)
            except Exception as exc:
                log.warning("worker %s: WebSocket connect failed, backing off: %s", self.name, exc)
            else:
                attempt = 0
                outcome = await self._run_live(stream, handle)
                if outcome == "shutdown":
                    return
                if isinstance(outcome, BaseException):
                    log.error("worker %s: reducer error, worker aborting: %s", self.name, outcome)
                    handle.error = outcome
                    return
                log.warning("worker %s: stream ended (%s), reconnecting", self.name, outcome)
            if handle._stop.is_set():
                return
            attempt += 1
            try:
                await asyncio.wait_for(handle._stop.wait(), _backoff(attempt))
            except asyncio.TimeoutError:
                pass

    async def _run_live(self, stream: Any, handle: AsyncProjectionHandle[S]) -> Union[str, BaseException]:
        worker = self._worker
        connection = _Connection(worker)
        loop = asyncio.get_running_loop()
        items = stream.__aiter__()
        stop = asyncio.ensure_future(handle._stop.wait())
        pending: Optional[asyncio.Future[StreamItem]] = None
        next_flush = loop.time() + worker.flush_interval
        try:
            while True:
                if pending is None:
                    pending = asyncio.ensure_future(items.__anext__())
                timeout = max(next_flush - loop.time(), 0.0) if worker.flusher is not None else None
                done, _ = await asyncio.wait({pending, stop}, timeout=timeout, return_when=asyncio.FIRST_COMPLETED)
                if stop in done:
                    await self._flush()
                    if connection.last_replay_position is not None:
                        try:
                            await self._client.save_checkpoint(self.name, connection.last_replay_position)
                        except Exception:
                            log.warning("worker %s: final checkpoint failed", self.name)
                    return "shutdown"
                if pending not in done:
                    await self._flush()
                    connection.since_flush = 0
                    next_flush = loop.time() + worker.flush_interval
                    continue
                try:
                    item = pending.result()
                except StopAsyncIteration:
                    await self._flush()
                    return "eof"
                except Exception as exc:
                    return f"stream error: {exc}"
                pending = None
                try:
                    actions = connection.on_item(item)
                except Exception as exc:
                    return exc
                try:
                    await self._act(actions, connection)
                except Exception as exc:
                    return f"checkpoint failed: {exc}"
        finally:
            for future in (pending, stop):
                if future is not None and not future.done():
                    future.cancel()
            try:
                await stream.close()
            except Exception:
                pass


class AsyncProjectionHandle(Generic[S]):
    """A running `AsyncProjectionWorker`. Call `stop()` to end it."""

    def __init__(self, worker: AsyncProjectionWorker[S]) -> None:
        self._worker = worker
        self._stop = asyncio.Event()
        self._task: Optional[asyncio.Future[None]] = None
        self.error: Optional[BaseException] = None
        """The reducer error that aborted the worker, if one did."""

    @property
    def state(self) -> S:
        """The in-memory reduced state, with no round-trip."""
        return self._worker.state

    @property
    def current_position(self) -> int:
        """Last WAL position applied during replay; live events carry none."""
        return self._worker._worker.position

    @property
    def is_caught_up(self) -> bool:
        """True once Core sent `replay_complete`; false again while reconnecting."""
        return self._worker._worker.caught_up

    @property
    def is_running(self) -> bool:
        return self._task is not None and not self._task.done()

    async def get_state(self, entity_id: str) -> Optional[Any]:
        """One entity's flushed row from the read model named after the worker; `None` until flushed."""
        page = await self._worker._client.read_model(self._worker.name).page(prefix=entity_id, limit=1)
        return _row(page, entity_id)

    async def stop(self) -> None:
        """Flush state and checkpoint the replay position, then end the task."""
        self._stop.set()
        if self._task is not None:
            await self._task


# --- Sync ---


class ProjectionWorker(Generic[S]):
    """`AsyncProjectionWorker` for `AllSourceClient`, running on a background thread.

    `state` and `current_position` are read without a lock; the reducer runs on
    the worker thread.
    """

    def __init__(
        self,
        client: AllSourceClient,
        *,
        name: str,
        reducer: Reducer[S],
        initial_state: S,
        event_types: Sequence[str] = (),
        checkpoint_interval: int = 100,
        state_flush_entities: Optional[StateFlusher[S]] = None,
        state_flush_every: Optional[int] = None,
        state_flush_interval: float = 5.0,
    ) -> None:
        self._client = client
        self._worker = _Worker(
            name,
            reducer,
            initial_state,
            event_types,
            checkpoint_interval,
            state_flush_entities,
            state_flush_every,
            state_flush_interval,
        )

    @property
    def name(self) -> str:
        return self._worker.name

    @property
    def state(self) -> S:
        return self._worker.state

    def _flush(self) -> None:
        entries = self._worker.flush_entries()
        if not entries:
            return
        try:
            upsert_read_model_rows(self._client, self.name, entries)
        except Exception:
            log.exception("worker %s: state flush failed, will retry next interval", self.name)

    def _act(self, actions: List[Action], connection: _Connection) -> None:
        for kind, position in actions:
            if kind == _FLUSH:
                self._flush()
            else:
                self._client.save_checkpoint(self.name, position)
                connection.checkpointed()

    def run_with_stream(self, stream: Iterable[StreamItem]) -> None:
        """Apply every item of `stream`, checkpointing and flushing as configured, then flush."""
        connection = _Connection(self._worker)
        for item in stream:
            self._act(connection.on_item(item), connection)
        self._flush()

    def start(self, stream_client: Optional[SyncEventStreamClient] = None) -> ProjectionHandle[S]:
        """Register the consumer and run the worker on a daemon thread; reconnects with backoff."""
        self._client.register_consumer(self.name, self._worker.event_types)
        if stream_client is None:
            credential = self._client._credential
            stream_client = SyncEventStreamClient(
                self._client._base_url,
                api_key=credential if isinstance(credential, str) else None,
                credential_provider=None if isinstance(credential, str) else credential,
            )
        handle: ProjectionHandle[S] = ProjectionHandle(self)
        thread = threading.Thread(
            target=self._run_forever, args=(stream_client, handle), name=f"projection-{self.name}", daemon=True
        )
        handle._thread = thread
        thread.start()
        return handle

    def _run_forever(self, stream_client: SyncEventStreamClient, handle: ProjectionHandle[S]) -> None:
        attempt = 0
        while not handle._stop.is_set():
            self._worker.caught_up = False
            try:
                stream = stream_client.connect(self.name, self._worker.event_types)
            except Exception as exc:
                log.warning("worker %s: WebSocket connect failed, backing off: %s", self.name, exc)
            else:
                attempt = 0
                handle._stream = stream
                outcome = self._run_live(stream, handle)
                handle._stream = None
                if outcome == "shutdown":
                    return
                if isinstance(outcome, BaseException):
                    log.error("worker %s: reducer error, worker aborting: %s", self.name, outcome)
                    handle.error = outcome
                    return
                log.warning("worker %s: stream ended (%s), reconnecting", self.name, outcome)
            attempt += 1
            if handle._stop.wait(_backoff(attempt)):
                return

    def _shutdown(self, connection: _Connection) -> str:
        self._flush()
        if connection.last_replay_position is not None:
            try:
                self._client.save_checkpoint(self.name, connection.last_replay_position)
            except Exception:
                log.warning("worker %s: final checkpoint failed", self.name)
        return "shutdown"

    def _run_live(self, stream: Any, handle: ProjectionHandle[S]) -> Union[str, BaseException]:
        worker = self._worker
        connection = _Connection(worker)
        next_flush = time.monotonic() + worker.flush_interval
        try:
            while True:
                if handle._stop.is_set():
                    return self._shutdown(connection)
                timeout = max(next_flush - time.monotonic(), 0.0) if worker.flusher is not None else None
                try:
                    item = stream.receive(timeout)
                except EOFError:
                    if handle._stop.is_set():
                        return self._shutdown(connection)
                    self._flush()
                    return "eof"
                except Exception as exc:
                    if handle._stop.is_set():
                        return self._shutdown(connection)
                    return f"stream error: {exc}"
                if item is None:
                    if worker.flusher is not None and time.monotonic() >= next_flush:
                        self._flush()
                        connection.since_flush = 0
                        next_flush = time.monotonic() + worker.flush_interval
                    continue
                try:
                    actions = connection.on_item(item)
                except Exception as exc:
                    return exc
                try:
                    self._act(actions, connection)
                except Exception as exc:
                    return f"checkpoint failed: {exc}"
        finally:
            try:
                stream.close()
            except Exception:
                pass


class ProjectionHandle(Generic[S]):
    """A running `ProjectionWorker`. Call `stop()` to end it."""

    def __init__(self, worker: ProjectionWorker[S]) -> None:
        self._worker = worker
        self._stop = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._stream: Any = None
        self.error: Optional[BaseException] = None
        """The reducer error that aborted the worker, if one did."""

    @property
    def state(self) -> S:
        return self._worker.state

    @property
    def current_position(self) -> int:
        return self._worker._worker.position

    @property
    def is_caught_up(self) -> bool:
        return self._worker._worker.caught_up

    @property
    def is_running(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    def get_state(self, entity_id: str) -> Optional[Any]:
        """One entity's flushed row from the read model named after the worker; `None` until flushed."""
        page = self._worker._client.read_model(self._worker.name).page(prefix=entity_id, limit=1)
        return _row(page, entity_id)

    def stop(self, timeout: Optional[float] = None) -> None:
        """Flush state and checkpoint the replay position, then join the thread."""
        self._stop.set()
        stream = self._stream
        if stream is not None:
            try:
                stream.close()
            except Exception:
                pass
        if self._thread is not None:
            self._thread.join(timeout)


def _as_provider(credential: Any) -> Callable[[], Union[str, Awaitable[str]]]:
    if isinstance(credential, str):
        return lambda: credential
    return credential  # type: ignore[no-any-return]

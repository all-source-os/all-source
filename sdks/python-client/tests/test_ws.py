"""Event stream frames, the WebSocket clients, projection workers and `Queue.ensure_view`."""

import asyncio
import json
import threading
import time
from typing import Any, Dict, Iterator, List, Optional, Tuple

import pytest
from pytest_httpx import HTTPXMock
from websockets.asyncio.server import ServerConnection, serve
from websockets.sync.server import ServerConnection as SyncServerConnection
from websockets.sync.server import serve as sync_serve

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    AsyncProjectionWorker,
    Event,
    EventStreamClient,
    Lagged,
    ProjectionWorker,
    QueueDefinitionMismatch,
    ReplayComplete,
    StreamedEvent,
    StreamError,
    StreamItem,
    StreamMode,
    SyncEventStreamClient,
)
from allsource_client.projection_worker import commit_chunks
from allsource_client.ws import build_ws_url, parse_frame

CORE = "http://localhost:3900"


def event_json(entity: str, version: int = 1, event_type: str = "asset.registered") -> Dict[str, Any]:
    return {
        "id": f"evt-{entity}-{version}",
        "event_type": event_type,
        "entity_id": entity,
        "payload": {"symbol": entity},
        "metadata": {},
        "timestamp": "2026-04-17T00:00:00Z",
        "version": version,
    }


def event(entity: str, version: int = 1) -> Event:
    return Event.from_dict(event_json(entity, version))


def replay(position: int, entity: str, version: int = 1) -> StreamItem:
    return StreamedEvent(position=position, event=event(entity, version), mode=StreamMode.REPLAY)


def live(entity: str, version: int = 1) -> StreamItem:
    return StreamedEvent(position=None, event=event(entity, version), mode=StreamMode.LIVE)


def count(state: int, _: Event) -> int:
    return state + 1


class TestFrames:
    def test_parses_a_replay_frame(self) -> None:
        frame = json.dumps({"type": "replay", "position": 42, "event": event_json("BTC")})
        item = parse_frame(frame, StreamMode.REPLAY)
        assert isinstance(item, StreamedEvent)
        assert item.position == 42 and item.mode is StreamMode.REPLAY
        assert item.event.event_type == "asset.registered"

    def test_parses_control_frames(self) -> None:
        assert parse_frame('{"type":"replay_complete","replayed":17}', StreamMode.REPLAY) == ReplayComplete(17)
        assert parse_frame('{"type":"lagged","missed":99}', StreamMode.LIVE) == Lagged(99)
        assert parse_frame('{"type":"subscribe","filters":[]}', StreamMode.LIVE) is None
        assert parse_frame('{"type":"future_thing"}', StreamMode.LIVE) is None

    def test_a_bare_event_takes_the_current_mode(self) -> None:
        item = parse_frame(json.dumps(event_json("ETH")), StreamMode.LIVE)
        assert isinstance(item, StreamedEvent)
        assert item.position is None and item.mode is StreamMode.LIVE

    @pytest.mark.parametrize(
        "frame",
        ["not json", '{"type":"replay","event":{}}', '{"type":"replay","position":1}', "[1]", '{"id":"x"}'],
    )
    def test_malformed_frames_are_stream_errors(self, frame: str) -> None:
        with pytest.raises(StreamError):
            parse_frame(frame, StreamMode.REPLAY)

    def test_ws_url(self) -> None:
        assert build_ws_url("http://localhost:3900/", "w 1&x") == (
            "ws://localhost:3900/api/v1/events/stream?consumer_id=w%201%26x"
        )
        assert build_ws_url("https://core.example", "w").startswith("wss://core.example/")
        with pytest.raises(StreamError):
            build_ws_url("localhost:3900", "w")
        with pytest.raises(StreamError):
            build_ws_url("ftp://x", "w")


FRAMES = [
    json.dumps({"type": "subscribe", "filters": ["asset."]}),
    json.dumps({"type": "replay", "position": 1, "event": event_json("BTC")}),
    json.dumps({"type": "replay", "position": 2, "event": event_json("ETH")}),
    json.dumps({"type": "replay_complete", "replayed": 2}),
    json.dumps(event_json("SOL")),
]


class Seen:
    def __init__(self) -> None:
        self.subscribes: List[Any] = []
        self.paths: List[str] = []
        self.auth: List[Optional[str]] = []


def async_handler(seen: Seen, frames: List[str], hold: bool):  # type: ignore[no-untyped-def]
    async def handler(connection: ServerConnection) -> None:
        assert connection.request is not None
        seen.paths.append(connection.request.path)
        seen.auth.append(connection.request.headers.get("Authorization"))
        seen.subscribes.append(json.loads(await connection.recv()))
        for frame in frames:
            await connection.send(frame)
        if hold:
            await connection.wait_closed()

    return handler


class TestEventStreamClient:
    async def test_subscribes_and_yields_replay_then_live(self) -> None:
        seen = Seen()
        async with serve(async_handler(seen, FRAMES, hold=False), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            client = EventStreamClient(f"http://127.0.0.1:{port}", "test-key")
            stream = await client.connect("worker-1", ["asset."])
            items = [item async for item in stream]

        assert seen.paths == ["/api/v1/events/stream?consumer_id=worker-1"]
        assert seen.auth == ["Bearer test-key"]
        assert seen.subscribes == [{"type": "subscribe", "filters": ["asset."]}]
        assert [type(i).__name__ for i in items] == ["StreamedEvent", "StreamedEvent", "ReplayComplete", "StreamedEvent"]
        assert isinstance(items[-1], StreamedEvent) and items[-1].mode is StreamMode.LIVE
        assert stream.mode is StreamMode.LIVE

    async def test_the_provider_is_asked_on_every_connect(self) -> None:
        seen = Seen()
        tokens = iter(["t-1", "t-2"])

        async def provider() -> str:
            return next(tokens)

        async with serve(async_handler(seen, [], hold=False), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            client = EventStreamClient(f"http://127.0.0.1:{port}", credential_provider=provider)
            for _ in range(2):
                await (await client.connect("w")).close()

        assert seen.auth == ["Bearer t-1", "Bearer t-2"]

    async def test_a_refused_connect_is_a_stream_error(self) -> None:
        with pytest.raises(StreamError):
            await EventStreamClient("http://127.0.0.1:1", "k").connect("w")

    def test_the_sync_client_reads_the_same_frames(self) -> None:
        seen = Seen()

        def handler(connection: SyncServerConnection) -> None:
            assert connection.request is not None
            seen.auth.append(connection.request.headers.get("Authorization"))
            seen.subscribes.append(json.loads(connection.recv()))
            for frame in FRAMES:
                connection.send(frame)

        with sync_serve(handler, "127.0.0.1", 0) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            port = server.socket.getsockname()[1]
            stream = SyncEventStreamClient(f"http://127.0.0.1:{port}", "k").connect("w", ["asset."])
            items = list(stream)
            server.shutdown()

        assert seen.auth == ["Bearer k"]
        assert len(items) == 4 and isinstance(items[2], ReplayComplete)


def ack_counter(httpx_mock: HTTPXMock, name: str = "test-worker") -> List[int]:
    positions: List[int] = []

    def ack(request: Any) -> Any:
        import httpx

        positions.append(json.loads(request.content)["position"])
        return httpx.Response(200, json={"status": "ok"})

    httpx_mock.add_callback(ack, url=f"{CORE}/api/v1/consumers/{name}/ack", method="POST", is_reusable=True)
    return positions


def make_worker(client: AllSourceClient, **options: Any) -> ProjectionWorker[int]:
    return ProjectionWorker(client, name="test-worker", reducer=count, initial_state=0, **options)


@pytest.fixture
def core() -> AllSourceClient:
    return AllSourceClient(api_key="test", base_url=CORE)


class TestWorkerLoop:
    def test_requires_a_name_and_a_reducer(self, core: AllSourceClient) -> None:
        with pytest.raises(ValueError):
            ProjectionWorker(core, name="", reducer=count, initial_state=0)
        with pytest.raises(ValueError):
            ProjectionWorker(core, name="w", reducer=None, initial_state=0)  # type: ignore[arg-type]

    def test_checkpoint_interval_defaults_to_100_and_is_at_least_1(self, core: AllSourceClient) -> None:
        assert make_worker(core)._worker.checkpoint_interval == 100
        assert make_worker(core, checkpoint_interval=0)._worker.checkpoint_interval == 1

    def test_runs_the_reducer_once_per_event(self, core: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        worker = make_worker(core, checkpoint_interval=1000)

        worker.run_with_stream([replay(1, "a"), replay(2, "b"), replay(3, "c")])

        assert worker.state == 3

    def test_checkpoint_fires_at_the_interval_boundary(
        self, core: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        acks = ack_counter(httpx_mock)
        worker = make_worker(core, checkpoint_interval=5)

        worker.run_with_stream([replay(i, f"e{i}") for i in range(1, 13)])

        assert acks == [5, 10]

    def test_replay_complete_triggers_a_final_checkpoint(
        self, core: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        acks = ack_counter(httpx_mock)
        worker = make_worker(core, checkpoint_interval=1000)

        worker.run_with_stream([replay(1, "a"), replay(2, "b"), ReplayComplete(2)])

        assert acks == [2]
        assert worker._worker.caught_up

    def test_live_events_do_not_checkpoint(self, core: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        worker = make_worker(core, checkpoint_interval=1)

        worker.run_with_stream([live("a"), live("b")])

        assert worker.state == 2
        assert httpx_mock.get_requests() == []

    def test_a_replayed_version_is_applied_once(self, core: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        worker = make_worker(core, checkpoint_interval=1000)

        worker.run_with_stream([replay(1, "a", 1), replay(2, "a", 2), replay(3, "a", 2), live("a", 1), live("a", 3)])

        assert worker.state == 3

    def test_a_reducer_error_propagates(self, core: AllSourceClient) -> None:
        def fail(state: int, _: Event) -> int:
            raise RuntimeError("bad event")

        worker = ProjectionWorker(core, name="w", reducer=fail, initial_state=0)
        with pytest.raises(RuntimeError, match="bad event"):
            worker.run_with_stream([replay(1, "a")])

    def test_state_is_flushed_to_the_read_model(self, core: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        acks = ack_counter(httpx_mock)
        mock_read_model(httpx_mock)
        worker = ProjectionWorker(
            core,
            name="test-worker",
            reducer=lambda state, ev: {**state, ev.entity_id: ev.version},
            initial_state={},
            checkpoint_interval=1000,
            state_flush_entities=lambda state: [(k, {"version": v}) for k, v in state.items()],
        )

        worker.run_with_stream([replay(1, "a"), replay(2, "b"), ReplayComplete(2)])

        commits = [json.loads(r.content) for r in httpx_mock.get_requests(method="PUT")]
        assert commits[0] == {
            "expected_revision": 4,
            "checkpoint": {"epoch": 2, "position": 9},
            "ready": True,
            "reset": True,
            "changes": {"a": {"version": 1}, "b": {"version": 1}},
        }
        assert acks == [2]

    def test_a_failed_flush_is_logged_not_raised(self, core: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        core._sleep = lambda _: None
        httpx_mock.add_response(url=f"{CORE}/api/v1/event-feed?limit=1", status_code=400, json={"error": "x"})
        worker = ProjectionWorker(
            core,
            name="w",
            reducer=count,
            initial_state=0,
            state_flush_entities=lambda state: [("total", state)],
        )

        worker.run_with_stream([live("a")])

        assert worker.state == 1

    def test_commit_chunks_split_at_500_changes(self) -> None:
        entries = [(f"k{i}", i) for i in range(1201)]
        assert [len(c) for c in commit_chunks(entries)] == [500, 500, 201]
        big = [(f"k{i}", "x" * 100_000) for i in range(3)]
        assert [len(c) for c in commit_chunks(big)] == [1, 1, 1]


def mock_read_model(httpx_mock: HTTPXMock, name: str = "test-worker") -> None:
    httpx_mock.add_response(
        url=f"{CORE}/api/v1/event-feed?limit=1",
        json={
            "tenant_id": "t",
            "cursor": {"epoch": 2, "position": 0},
            "head": {"epoch": 2, "position": 9},
            "events": [],
            "positions": [],
            "caught_up": True,
        },
        is_reusable=True,
    )
    httpx_mock.add_response(
        url=f"{CORE}/api/v1/read-models/{name}?limit=1",
        json={
            "revision": 4,
            "content_revision": 4,
            "checkpoint": {"epoch": 1, "position": 3},
            "ready": True,
            "unchanged": False,
            "rows": {},
            "next": None,
        },
        is_reusable=True,
    )
    httpx_mock.add_response(
        url=f"{CORE}/api/v1/read-models/{name}", method="PUT", json={"revision": 5}, is_reusable=True
    )


def register(httpx_mock: HTTPXMock, name: str = "test-worker") -> None:
    httpx_mock.add_response(
        url=f"{CORE}/api/v1/consumers",
        method="POST",
        json={"consumer_id": name, "event_type_filters": ["asset."], "cursor_position": None},
    )


async def wait_for(condition: Any, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while not condition():
        assert time.monotonic() < deadline, "condition not met in time"
        await asyncio.sleep(0.01)


class TestAsyncWorkerLifecycle:
    async def test_start_replays_checkpoints_and_stops(self, httpx_mock: HTTPXMock) -> None:
        register(httpx_mock)
        acks = ack_counter(httpx_mock)
        seen = Seen()
        client = AllSourceAsyncClient(api_key="test", base_url=CORE)
        async with serve(async_handler(seen, FRAMES, hold=True), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            worker: AsyncProjectionWorker[int] = AsyncProjectionWorker(
                client, name="test-worker", reducer=count, initial_state=0, event_types=["asset."]
            )
            handle = await worker.start(EventStreamClient(f"http://127.0.0.1:{port}", "test"))
            await wait_for(lambda: handle.is_caught_up and handle.state == 3)
            assert handle.current_position == 2
            await handle.stop()

        assert not handle.is_running and handle.error is None
        assert acks == [2, 2], "replay_complete, then the final checkpoint on stop"
        assert seen.subscribes == [{"type": "subscribe", "filters": ["asset."]}]
        register_body = json.loads(httpx_mock.get_requests(method="POST")[0].content)
        assert register_body == {"consumer_id": "test-worker", "event_type_filters": ["asset."]}
        await client.close()

    async def test_it_reconnects_after_the_server_closes(self, httpx_mock: HTTPXMock) -> None:
        register(httpx_mock)
        seen = Seen()
        client = AllSourceAsyncClient(api_key="test", base_url=CORE)
        async with serve(async_handler(seen, FRAMES[:2], hold=False), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            worker: AsyncProjectionWorker[int] = AsyncProjectionWorker(
                client, name="test-worker", reducer=count, initial_state=0
            )
            handle = await worker.start(EventStreamClient(f"http://127.0.0.1:{port}", "test"))
            await wait_for(lambda: len(seen.paths) >= 2)
            await handle.stop()

        assert handle.state == 1, "the replayed version is not applied twice"
        await client.close()

    async def test_a_reducer_error_aborts_the_worker(self, httpx_mock: HTTPXMock) -> None:
        register(httpx_mock)

        def fail(state: int, _: Event) -> int:
            raise RuntimeError("bad event")

        client = AllSourceAsyncClient(api_key="test", base_url=CORE)
        async with serve(async_handler(Seen(), FRAMES, hold=True), "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            worker: AsyncProjectionWorker[int] = AsyncProjectionWorker(
                client, name="test-worker", reducer=fail, initial_state=0
            )
            handle = await worker.start(EventStreamClient(f"http://127.0.0.1:{port}", "test"))
            await wait_for(lambda: not handle.is_running)

        assert isinstance(handle.error, RuntimeError)
        await client.close()

    async def test_get_state_reads_the_flushed_row(self, httpx_mock: HTTPXMock) -> None:
        register(httpx_mock)
        httpx_mock.add_response(
            url=f"{CORE}/api/v1/read-models/test-worker?prefix=a&limit=1",
            json={"revision": 1, "rows": {"a": {"n": 1}}, "next": None},
        )
        client = AllSourceAsyncClient(api_key="test", base_url=CORE)
        worker: AsyncProjectionWorker[int] = AsyncProjectionWorker(
            client, name="test-worker", reducer=count, initial_state=0
        )
        handle = await worker.start(EventStreamClient("http://127.0.0.1:1", "test"))

        assert await handle.get_state("a") == {"n": 1}
        await handle.stop()
        await client.close()


class TestSyncWorkerLifecycle:
    def test_start_replays_checkpoints_and_stops(self, httpx_mock: HTTPXMock) -> None:
        register(httpx_mock)
        acks = ack_counter(httpx_mock)
        auth: List[Optional[str]] = []

        def handler(connection: SyncServerConnection) -> None:
            assert connection.request is not None
            auth.append(connection.request.headers.get("Authorization"))
            connection.recv()
            for frame in FRAMES:
                connection.send(frame)
            try:
                connection.recv()
            except Exception:
                pass

        client = AllSourceClient(api_key="test", base_url=CORE)
        with sync_serve(handler, "127.0.0.1", 0) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            port = server.socket.getsockname()[1]
            worker = make_worker(client)
            handle = worker.start(SyncEventStreamClient(f"http://127.0.0.1:{port}", "test"))
            deadline = time.monotonic() + 5
            while not (handle.is_caught_up and handle.state == 3):
                assert time.monotonic() < deadline
                time.sleep(0.01)
            handle.stop(timeout=5)
            server.shutdown()

        assert not handle.is_running
        assert handle.current_position == 2
        assert acks == [2, 2]
        assert auth == ["Bearer test"]


class TestQueueEnsureView:
    def test_ensure_view_defines_a_missing_view_once(self, httpx_mock: HTTPXMock) -> None:
        view = f"{CORE}/api/v1/views/queue_triage"
        httpx_mock.add_response(url=view, method="GET", status_code=404, json={"error": "view_not_found"})
        httpx_mock.add_response(url=view, method="PUT", json={"view": "queue_triage", "generation": 1})
        client = AllSourceClient(api_key="k", base_url=CORE)
        queue = client.queue("triage")

        queue.ensure_view()
        queue.ensure_view()

        assert [r.method for r in httpx_mock.get_requests()] == ["GET", "PUT"]

    async def test_async_ensure_view_refuses_a_different_definition(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            url=f"{CORE}/api/v1/views/queue_triage",
            json={"view": "queue_triage", "definition": {"other": True}, "generation": 2},
        )
        client = AllSourceAsyncClient(api_key="k", base_url=CORE)

        with pytest.raises(QueueDefinitionMismatch) as err:
            await client.queue("triage").ensure_view()

        assert err.value.stored_generation == 2
        await client.close()

"""Scripted transport and seams for queue tests, shared by the sync and async clients.

A `Script` serves a list of exchanges in order, checks each request against its
exchange, moves the scripted clock to an exchange's `now` before answering, and
sets the call's stop event once the last exchange is answered. Any request past
the last exchange is recorded as an error and fails the test.
"""

from __future__ import annotations

import asyncio
import inspect
import json
import threading
import time
from datetime import datetime, timedelta, timezone
from typing import Any, Callable, Dict, Iterator, List, Optional, Union

import httpx

from allsource_client import AllSourceAsyncClient, AllSourceClient

BASE_URL = "http://localhost:3902"
CALLER = {"X-Allsource-Caller": "queue.triage"}
LANES = ["urgent", "default"]


def ts(value: str) -> datetime:
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%S.%fZ").replace(tzinfo=timezone.utc)


def assert_exchange_request(request: httpx.Request, expected: Dict[str, Any]) -> None:
    """The five contract rules, plus `body_bytes` and no unlisted `X-Consistency`."""
    assert request.method == expected["method"], (request.method, expected["method"])
    assert request.url.raw_path.split(b"?")[0].decode() == expected["path"]
    assert dict(request.url.params) == expected["query"], (dict(request.url.params), expected["query"])
    for name, value in expected["headers"].items():
        assert request.headers.get(name) == value, (name, request.headers.get(name), value)
    for name in ("If-None-Match", "X-Consistency"):
        if name not in expected["headers"]:
            assert name not in request.headers, name
    if "body_bytes" in expected:
        assert request.content == expected["body_bytes"].encode("utf-8")
    elif expected["body"] is None:
        assert request.content == b""
    else:
        assert json.loads(request.content) == expected["body"], (
            json.loads(request.content),
            expected["body"],
        )


class Script:
    """Serves `exchanges` in order; an exchange whose `request` is `None` is not checked."""

    def __init__(
        self,
        exchanges: List[Dict[str, Any]],
        *,
        now: Optional[str] = None,
        ids: Optional[List[str]] = None,
        asynchronous: bool = False,
    ) -> None:
        self.exchanges = exchanges
        self.clock = ts(now) if now else datetime(2026, 12, 5, 10, 0, tzinfo=timezone.utc)
        self.ids: Iterator[str] = iter(ids or [])
        self.requests: List[httpx.Request] = []
        self.errors: List[str] = []
        self.sleeps: List[timedelta] = []
        self.asynchronous = asynchronous
        self.stop: Union[threading.Event, asyncio.Event] = (
            asyncio.Event() if asynchronous else threading.Event()
        )
        self._lock = threading.Lock()

    @classmethod
    def from_fixture(cls, fx: Dict[str, Any], asynchronous: bool) -> Script:
        if "exchanges" in fx:
            exchanges = fx["exchanges"]
        elif fx["request"] is None:
            exchanges = []
        else:
            exchanges = [{"request": fx["request"], "response": fx["response"]}]
        return cls(exchanges, now=fx.get("now"), ids=fx.get("ids"), asynchronous=asynchronous)

    def handler(self, request: httpx.Request) -> httpx.Response:
        with self._lock:
            index = len(self.requests)
            self.requests.append(request)
            if index >= len(self.exchanges):
                message = f"unexpected request {index}: {request.method} {request.url}"
                self.errors.append(message)
                raise AssertionError(message)
            exchange = self.exchanges[index]
            if exchange.get("request") is not None:
                try:
                    assert_exchange_request(request, exchange["request"])
                except AssertionError as err:
                    self.errors.append(f"request {index}: {err!r}")
                    raise
            if "now" in exchange:
                self.clock = ts(exchange["now"])
            if index == len(self.exchanges) - 1:
                self.stop.set()
            response = exchange["response"]
        if response is None:
            raise httpx.ConnectError("no answer", request=request)
        body = response.get("body")
        content = b"" if body is None else json.dumps(body).encode("utf-8")
        headers = dict(response.get("headers") or {})
        if body is not None:
            headers.setdefault("Content-Type", "application/json")
        return httpx.Response(response["status"], headers=headers, content=content)

    # --- seams ---

    def now(self) -> datetime:
        return self.clock

    def new_id(self) -> str:
        return next(self.ids)

    def record_sleep(self, delay: timedelta) -> None:
        self.sleeps.append(delay)
        self.clock += delay

    async def record_sleep_async(self, delay: timedelta) -> None:
        self.record_sleep(delay)

    def seams(self) -> Dict[str, Any]:
        return {
            "clock": self.now,
            "sleep": self.record_sleep_async if self.asynchronous else self.record_sleep,
            "new_id": self.new_id,
            "start_offset": lambda n: 0,
            "random": lambda: 0.0,
        }


class Harness:
    """Drives one queue through either client with the same awaitable surface."""

    def __init__(self, script: Script, mode: str) -> None:
        self.script = script
        self.mode = mode
        transport = httpx.MockTransport(script.handler)
        headers = {"Content-Type": "application/json", "Authorization": "Bearer test-key"}
        if mode == "async":
            self.client: Union[AllSourceClient, AllSourceAsyncClient] = AllSourceAsyncClient(
                api_key="test-key", base_url=BASE_URL
            )
            self.client._http = httpx.AsyncClient(
                base_url=BASE_URL, headers=headers, transport=transport
            )
        else:
            self.client = AllSourceClient(api_key="test-key", base_url=BASE_URL)
            self.client._http = httpx.Client(base_url=BASE_URL, headers=headers, transport=transport)
        self._works: List[Any] = []

    def queue(self, name: str = "triage", **options: Any) -> Any:
        options.setdefault("lanes", LANES)
        for key, value in self.script.seams().items():
            options.setdefault(key, value)
        return self.client.queue(name, **options)

    async def call(self, fn: Callable[..., Any], *args: Any, **kwargs: Any) -> Any:
        result = fn(*args, **kwargs)
        if inspect.isawaitable(result):
            return await result
        return result

    def work(self, queue: Any, worker: str = "worker-1", **kwargs: Any) -> Any:
        stream = queue.work(worker=worker, stop=self.script.stop, **kwargs)
        self._works.append(stream)
        return stream

    async def next_job(self, stream: Any) -> Any:
        if self.mode == "async":
            try:
                return await stream.__anext__()
            except StopAsyncIteration:
                return None
        return next(stream, None)

    async def close(self) -> None:
        for stream in self._works:
            if self.mode == "async":
                await stream.aclose()
            else:
                stream.close()
        if self.mode == "async":
            await self.client.close()
        else:
            self.client.close()

    async def wait_for_requests(self, count: int, seconds: float = 5.0) -> None:
        deadline = time.monotonic() + seconds
        while len(self.script.requests) < count and time.monotonic() < deadline:
            if self.mode == "async":
                await asyncio.sleep(0.01)
            else:
                time.sleep(0.01)
        assert len(self.script.requests) >= count, (len(self.script.requests), count)

    def bodies(self) -> List[Any]:
        return [json.loads(r.content) if r.content else None for r in self.script.requests]

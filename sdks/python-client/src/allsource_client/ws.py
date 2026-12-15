"""WebSocket client for Core's `/api/v1/events/stream`. Needs the `ws` extra.

The client connects to `ws(s)://<host>/api/v1/events/stream?consumer_id=<name>`
and sends `{"type": "subscribe", "filters": [...]}`. Core then sends:

- `{"type": "replay", "position": N, "event": {...}}` while catching up,
- `{"type": "replay_complete", "replayed": N}` once, switching to live,
- a bare event (no `type`) for each live event,
- `{"type": "lagged", "missed": N}` when its broadcast channel overflowed.
"""

from __future__ import annotations

import enum
import inspect
import json
from dataclasses import dataclass
from typing import Any, AsyncIterator, Iterator, List, Optional, Sequence, Union
from urllib.parse import quote

from allsource_client.credentials import AsyncCredentialProvider, CredentialProvider
from allsource_client.types import AllSourceError, Event


class StreamError(AllSourceError):
    """The WebSocket transport failed or sent a frame that does not parse."""

    def __init__(self, message: str) -> None:
        super().__init__("websocket", message)


class StreamMode(enum.Enum):
    REPLAY = "replay"
    """Catch-up replay: `position` is authoritative."""
    LIVE = "live"
    """Live delivery: `position` is `None`."""


@dataclass
class StreamedEvent:
    position: Optional[int]
    event: Event
    mode: StreamMode


@dataclass
class ReplayComplete:
    """Catch-up finished; later events are live."""

    replayed: int


@dataclass
class Lagged:
    """Core dropped `missed` events; reconnect from a known position to catch up."""

    missed: int


StreamItem = Union[StreamedEvent, ReplayComplete, Lagged]


def build_ws_url(base_url: str, consumer_id: str) -> str:
    """The stream URL for `consumer_id` on the Core at `base_url` (http, https, ws or wss)."""
    trimmed = base_url.rstrip("/")
    scheme, sep, host = trimmed.partition("://")
    if not sep:
        raise StreamError(f"invalid base_url (missing scheme): {base_url}")
    ws_scheme = {"http": "ws", "https": "wss", "ws": "ws", "wss": "wss"}.get(scheme)
    if ws_scheme is None:
        raise StreamError(f"unsupported scheme {scheme!r} (expected http/https/ws/wss)")
    return f"{ws_scheme}://{host}/api/v1/events/stream?consumer_id={quote(consumer_id, safe='')}"


def parse_frame(text: str, mode: StreamMode) -> Optional[StreamItem]:
    """One text frame as a stream item, or `None` for a frame to skip."""
    try:
        value = json.loads(text)
    except ValueError as exc:
        raise StreamError(f"invalid JSON frame: {exc}") from exc
    if not isinstance(value, dict):
        raise StreamError("frame is not a JSON object")
    kind = value.get("type")
    if kind is None:
        return StreamedEvent(position=None, event=_event(value), mode=mode)
    if kind == "replay":
        position = value.get("position")
        if not isinstance(position, int):
            raise StreamError("replay frame missing position")
        event = value.get("event")
        if not isinstance(event, dict):
            raise StreamError("replay frame missing event")
        return StreamedEvent(position=position, event=_event(event), mode=StreamMode.REPLAY)
    if kind == "replay_complete":
        return ReplayComplete(replayed=_count(value.get("replayed")))
    if kind == "lagged":
        return Lagged(missed=_count(value.get("missed")))
    return None


def _count(value: Any) -> int:
    return value if isinstance(value, int) else 0


def _event(data: dict) -> Event:  # type: ignore[type-arg]
    try:
        return Event.from_dict(data)
    except KeyError as exc:
        raise StreamError(f"event frame missing {exc}") from exc


def _subscribe(filters: Sequence[str]) -> str:
    return json.dumps({"type": "subscribe", "filters": list(filters)})


def _check_token(token: object) -> str:
    if not isinstance(token, str) or not token:
        raise ValueError("credential provider must return a non-empty bearer string")
    return token


def _import_error() -> ImportError:
    return ImportError("the event stream needs the `ws` extra: pip install 'allsource-client[ws]'")


class _Decoder:
    def __init__(self) -> None:
        self.mode = StreamMode.REPLAY

    def decode(self, message: Union[str, bytes]) -> Optional[StreamItem]:
        if not isinstance(message, str):
            return None
        item = parse_frame(message, self.mode)
        if isinstance(item, ReplayComplete):
            self.mode = StreamMode.LIVE
        return item


class EventStream:
    """Async iterator of `StreamItem`s over one connection. Ends when Core closes it."""

    def __init__(self, connection: Any) -> None:
        self._connection = connection
        self._decoder = _Decoder()

    @property
    def mode(self) -> StreamMode:
        """`REPLAY` until `replay_complete` arrives, then `LIVE`."""
        return self._decoder.mode

    def __aiter__(self) -> AsyncIterator[StreamItem]:
        return self._items()

    async def _items(self) -> AsyncIterator[StreamItem]:
        from websockets.exceptions import ConnectionClosedError, ConnectionClosedOK

        while True:
            try:
                message = await self._connection.recv()
            except ConnectionClosedOK:
                return
            except ConnectionClosedError as exc:
                raise StreamError(f"read failed: {exc}") from exc
            item = self._decoder.decode(message)
            if item is not None:
                yield item

    async def close(self) -> None:
        await self._connection.close()


class EventStreamClient:
    """Opens subscriptions to Core's event stream, asynchronously.

    Pass exactly one of `api_key` and `credential_provider`; the provider is asked
    for the bearer on every connect.
    """

    def __init__(
        self,
        base_url: str,
        api_key: Optional[str] = None,
        *,
        credential_provider: Optional[AsyncCredentialProvider] = None,
    ) -> None:
        self._base_url = base_url
        self._credential: Union[str, AsyncCredentialProvider, None] = (
            credential_provider if credential_provider is not None else api_key
        )

    async def _bearer(self) -> str:
        credential = self._credential
        if credential is None or isinstance(credential, str):
            return _check_token(credential)
        token = credential()
        if inspect.isawaitable(token):
            token = await token
        return _check_token(token)

    async def connect(self, consumer_id: str, filters: Sequence[str] = ()) -> EventStream:
        """Subscribe as durable consumer `consumer_id` with prefix `filters`.

        Core replays events since the consumer's last ack, then delivers live.
        """
        try:
            from websockets.asyncio.client import connect
            from websockets.exceptions import WebSocketException
        except ImportError as exc:
            raise _import_error() from exc
        url = build_ws_url(self._base_url, consumer_id)
        headers = {"Authorization": f"Bearer {await self._bearer()}"}
        try:
            connection = await connect(url, additional_headers=headers)
            await connection.send(_subscribe(filters))
        except (OSError, WebSocketException) as exc:
            raise StreamError(f"connect failed: {exc}") from exc
        return EventStream(connection)


class SyncEventStream:
    """Iterator of `StreamItem`s over one blocking connection."""

    def __init__(self, connection: Any) -> None:
        self._connection = connection
        self._decoder = _Decoder()

    @property
    def mode(self) -> StreamMode:
        return self._decoder.mode

    def __iter__(self) -> Iterator[StreamItem]:
        from websockets.exceptions import ConnectionClosedError, ConnectionClosedOK

        while True:
            try:
                message = self._connection.recv()
            except ConnectionClosedOK:
                return
            except ConnectionClosedError as exc:
                raise StreamError(f"read failed: {exc}") from exc
            item = self._decoder.decode(message)
            if item is not None:
                yield item

    def receive(self, timeout: Optional[float] = None) -> Optional[StreamItem]:
        """The next item, or `None` after `timeout` seconds or on a skipped frame.

        Raises `EOFError` once Core closed the connection cleanly.
        """
        from websockets.exceptions import ConnectionClosedError, ConnectionClosedOK

        try:
            message = self._connection.recv(timeout)
        except TimeoutError:
            return None
        except ConnectionClosedOK as exc:
            raise EOFError from exc
        except ConnectionClosedError as exc:
            raise StreamError(f"read failed: {exc}") from exc
        return self._decoder.decode(message)

    def close(self) -> None:
        self._connection.close()


class SyncEventStreamClient:
    """`EventStreamClient` over a blocking connection."""

    def __init__(
        self,
        base_url: str,
        api_key: Optional[str] = None,
        *,
        credential_provider: Optional[CredentialProvider] = None,
    ) -> None:
        self._base_url = base_url
        self._credential: Union[str, CredentialProvider, None] = (
            credential_provider if credential_provider is not None else api_key
        )

    def _bearer(self) -> str:
        credential = self._credential
        if credential is None or isinstance(credential, str):
            return _check_token(credential)
        return _check_token(credential())

    def connect(self, consumer_id: str, filters: Sequence[str] = ()) -> SyncEventStream:
        try:
            from websockets.sync.client import connect
            from websockets.exceptions import WebSocketException
        except ImportError as exc:
            raise _import_error() from exc
        url = build_ws_url(self._base_url, consumer_id)
        headers = {"Authorization": f"Bearer {self._bearer()}"}
        try:
            # Entered by hand: the stream outlives this call and `close()` ends it.
            connection = connect(url, additional_headers=headers).__enter__()
            connection.send(_subscribe(filters))
        except (OSError, WebSocketException) as exc:
            raise StreamError(f"connect failed: {exc}") from exc
        return SyncEventStream(connection)


__all__: List[str] = [
    "EventStream",
    "EventStreamClient",
    "Lagged",
    "ReplayComplete",
    "StreamError",
    "StreamItem",
    "StreamMode",
    "StreamedEvent",
    "SyncEventStream",
    "SyncEventStreamClient",
]

"""Requests and parsers for entity listing, projections, replays, consumers and streams.

Shared by the sync and async clients; nothing here performs I/O.
"""

from __future__ import annotations

from typing import Any, Dict, List, Mapping, Optional, Sequence

import httpx

from allsource_client._protocol import Request, _data, parse_json, segment
from allsource_client.models import (
    ConsumerEvent,
    ConsumerState,
    DetectDuplicatesResponse,
    ListEntitiesResponse,
    ListStreamsResponse,
    ProjectionReplayAnalysis,
    ProjectionReplayRun,
    ProjectionsResponse,
    TenantStats,
)
from allsource_client.types import ProtocolError

DEFAULT_PAGE_SIZE = 100
STREAM_SORTS = ("events", "bytes")
SORT_ORDERS = ("asc", "desc")


def _body(response: httpx.Response) -> Dict[str, Any]:
    result = parse_json(response)
    return result if isinstance(result, dict) else {}


def _order(order: Optional[str]) -> Optional[str]:
    if order is not None and order not in SORT_ORDERS:
        raise ValueError(f"order must be 'asc' or 'desc', got {order!r}")
    return order


# --- Entities ---


def list_entities_request(
    *,
    event_type_prefix: Optional[str] = None,
    limit: Optional[int] = None,
    offset: Optional[int] = None,
    order: Optional[str] = None,
) -> Request:
    params: Dict[str, str] = {}
    if event_type_prefix is not None:
        params["event_type_prefix"] = event_type_prefix
    if limit is not None:
        params["limit"] = str(limit)
    if offset is not None:
        params["offset"] = str(offset)
    if _order(order) is not None:
        params["order"] = str(order)
    return Request("GET", "/api/v1/entities", params=params)


def parse_list_entities(response: httpx.Response) -> ListEntitiesResponse:
    return ListEntitiesResponse.from_dict(_body(response))


def detect_duplicates_request(
    event_type_prefix: str,
    group_by: str,
    *,
    limit: Optional[int] = None,
    offset: Optional[int] = None,
) -> Request:
    params = {"event_type_prefix": event_type_prefix, "group_by": group_by}
    if limit is not None:
        params["limit"] = str(limit)
    if offset is not None:
        params["offset"] = str(offset)
    return Request("GET", "/api/v1/entities/duplicates", params=params)


def parse_detect_duplicates(response: httpx.Response) -> DetectDuplicatesResponse:
    return DetectDuplicatesResponse.from_dict(_body(response))


# --- Projections and replays ---


def list_projections_request() -> Request:
    return Request("GET", "/api/v1/projections")


def parse_projections(response: httpx.Response) -> ProjectionsResponse:
    return ProjectionsResponse.from_dict(_body(response))


def replay_preview_request(projection_name: str) -> Request:
    return Request("POST", "/api/replay/preview", body={"projection_name": projection_name})


def replay_start_request(projection_name: str) -> Request:
    return Request("POST", "/api/replay", body={"projection_name": projection_name})


def replay_list_request() -> Request:
    return Request("GET", "/api/replay")


def replay_get_request(replay_id: str) -> Request:
    return Request("GET", f"/api/replay/{segment(replay_id)}")


def replay_cancel_request(replay_id: str) -> Request:
    return Request("POST", f"/api/replay/{segment(replay_id)}/cancel", body={})


def parse_replay_analysis(response: httpx.Response) -> ProjectionReplayAnalysis:
    data = _data(parse_json(response))
    return ProjectionReplayAnalysis.from_dict(data if isinstance(data, dict) else {})


def parse_replay_run(response: httpx.Response) -> ProjectionReplayRun:
    data = _data(parse_json(response))
    return ProjectionReplayRun.from_dict(data if isinstance(data, dict) else {})


def parse_replay_runs(response: httpx.Response) -> List[ProjectionReplayRun]:
    data = _data(parse_json(response))
    return [ProjectionReplayRun.from_dict(r) for r in data] if isinstance(data, list) else []


# --- Durable consumers ---


def register_consumer_request(consumer_id: str, event_type_filters: Sequence[str]) -> Request:
    body = {"consumer_id": consumer_id, "event_type_filters": list(event_type_filters)}
    return Request("POST", "/api/v1/consumers", body=body)


def get_consumer_request(consumer_id: str) -> Request:
    return Request("GET", f"/api/v1/consumers/{segment(consumer_id)}")


def parse_consumer(response: httpx.Response) -> ConsumerState:
    return ConsumerState.from_dict(_body(response))


def poll_consumer_request(consumer_id: str, limit: Optional[int] = None) -> Request:
    params = {"limit": str(limit)} if limit is not None else {}
    return Request("GET", f"/api/v1/consumers/{segment(consumer_id)}/events", params=params)


def parse_consumer_events(response: httpx.Response) -> List[ConsumerEvent]:
    return [ConsumerEvent.from_dict(e) for e in _body(response).get("events") or []]


def ack_consumer_request(consumer_id: str, position: int) -> Request:
    return Request(
        "POST", f"/api/v1/consumers/{segment(consumer_id)}/ack", body={"position": position}
    )


# --- Streams ---


def list_streams_request(
    *,
    with_bytes: bool = False,
    sort: Optional[str] = None,
    limit: Optional[int] = None,
    offset: Optional[int] = None,
) -> Request:
    params: Dict[str, str] = {}
    if with_bytes:
        params["with_bytes"] = "true"
    if sort is not None:
        if sort not in STREAM_SORTS:
            raise ValueError(f"sort must be 'events' or 'bytes', got {sort!r}")
        params["sort"] = sort
    if limit is not None:
        params["limit"] = str(limit)
    if offset is not None:
        params["offset"] = str(offset)
    return Request("GET", "/api/v1/streams", params=params)


def parse_list_streams(response: httpx.Response, with_bytes: bool) -> ListStreamsResponse:
    return ListStreamsResponse.judge(_body(response), with_bytes)


def tenant_stats_request() -> Request:
    return Request("GET", "/api/v1/stats")


def parse_tenant_stats(response: httpx.Response) -> TenantStats:
    body = _body(response)
    census = body.get("event_types")
    if not isinstance(census, dict):
        raise ProtocolError("stats reply carries no `event_types` census")
    return TenantStats(
        event_types={str(k): int(v) for k, v in census.items() if isinstance(v, int)},
        oldest=body.get("oldest_event") if isinstance(body.get("oldest_event"), str) else None,
        newest=body.get("newest_event") if isinstance(body.get("newest_event"), str) else None,
    )


# --- Offset pagination ---


class PageWalk:
    """State of one `limit`/`offset` walk over a stable total order.

    A server that drops `offset` answers every request with page one; the walk
    notices because the page's first item repeats, and raises `ProtocolError`
    instead of looping. Core applies `offset` since the fix for issue #250.
    """

    def __init__(self, what: str, page_size: Optional[int], offset: Optional[int]) -> None:
        self.what = what
        self.page_size = max(page_size if page_size is not None else DEFAULT_PAGE_SIZE, 1)
        self.offset = offset or 0
        self.exhausted = False
        self._last_head: Optional[str] = None
        self._requested = self.offset

    def start(self) -> int:
        """The offset to request next."""
        self._requested = self.offset
        return self._requested

    def accept(self, head: Optional[str], fetched: int, done: bool) -> bool:
        """Record a page; True when it carries items to return.

        `done` is the server's verdict that nothing follows; a short page ends
        the walk too, which covers an older Core that sends no `has_more`.
        """
        if self._requested > 0 and head is not None and head == self._last_head:
            self.exhausted = True
            raise ProtocolError(
                f"server ignored `offset={self._requested}`: this page of {self.what} starts "
                f"at `{head}` again, the same item the previous page started at. Core applies "
                "`offset` on the list endpoints since the fix for issue #250; an older Core "
                "drops it and serves page one forever. Upgrade Core, or narrow the query so "
                "one page covers it."
            )
        self._last_head = head
        self.offset += fetched
        if done or fetched < self.page_size:
            self.exhausted = True
        return fetched > 0


def query_events_page_kwargs(
    filters: Mapping[str, Any], walk: PageWalk, read_id: Any
) -> Dict[str, Any]:
    return {**filters, "limit": walk.page_size, "offset": walk.start(), "read_id": read_id}

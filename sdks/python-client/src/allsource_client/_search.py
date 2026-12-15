"""Hosted event search (ADR-023): requests, results and typed refusals, shared by both clients."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional

import httpx

from allsource_client import _protocol as proto
from allsource_client.types import AllSourceError

INDEX_BUILDING = "index_building"
SEARCH_CODES = frozenset(
    {INDEX_BUILDING, "search_capacity", "search_unavailable", "invalid_input", "tenant_mismatch"}
)
DEFAULT_SEARCH_INDEX_WAIT = 30.0
DEFAULT_INDEX_BUILDING_RETRY = 2.0


class SearchError(AllSourceError):
    """A search refusal; `code` is Core's `error` code."""

    def __init__(self, code: str, message: str, status_code: int, body: Any = None) -> None:
        super().__init__(code=code, message=message, status_code=status_code, body=body)


class SearchIndexBuildingError(SearchError):
    """`503 index_building` outlasted `search_index_wait`: the tenant's index is still being built."""

    def __init__(
        self, message: str, status_code: int, retry_after: Optional[float], body: Any = None
    ) -> None:
        super().__init__(INDEX_BUILDING, message, status_code, body)
        self.retry_after = retry_after


class SearchCapacityError(SearchError):
    """`503 search_capacity`: Core's search index is full and this tenant cannot enroll. Not retried."""

    def __init__(self, message: str, status_code: int, body: Any = None) -> None:
        super().__init__("search_capacity", message, status_code, body)


class SearchUnavailableError(SearchError):
    """`503 search_unavailable`: no embedder, the index failed to start, or the query embedding failed."""

    def __init__(self, message: str, status_code: int, body: Any = None) -> None:
        super().__init__("search_unavailable", message, status_code, body)


@dataclass(frozen=True)
class SearchHit:
    """One hit. Semantic hits carry no `semantic_score` or `keyword_score`."""

    event_id: str
    score: float
    event_type: str
    entity_id: str
    timestamp: str
    payload: Any
    semantic_score: Optional[float] = None
    keyword_score: Optional[float] = None

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> SearchHit:
        return cls(
            event_id=str(data["event_id"]),
            score=float(data["score"]),
            event_type=str(data["event_type"]),
            entity_id=str(data["entity_id"]),
            timestamp=str(data["timestamp"]),
            payload=data.get("payload"),
            semantic_score=data.get("semantic_score"),
            keyword_score=data.get("keyword_score"),
        )


@dataclass(frozen=True)
class SearchResult:
    """Hits, plus `partial` (`X-Allsource-Search-Partial: true`, the tenant hit its index cap)
    and `mode` (`X-Allsource-Search-Mode`, e.g. `"keyword"` without an embedder; `None` when absent)."""

    hits: List[SearchHit] = field(default_factory=list)
    partial: bool = False
    mode: Optional[str] = None


def _set(target: Dict[str, Any], key: str, value: Any) -> None:
    if value is not None:
        target[key] = value


def hybrid_request(
    query: str,
    *,
    limit: Optional[int] = None,
    event_type: Optional[str] = None,
    entity_id: Optional[str] = None,
    semantic_weight: Optional[float] = None,
    keyword_weight: Optional[float] = None,
) -> proto.Request:
    body: Dict[str, Any] = {"query": query}
    _set(body, "limit", limit)
    _set(body, "event_type", event_type)
    _set(body, "entity_id", entity_id)
    _set(body, "semantic_weight", semantic_weight)
    _set(body, "keyword_weight", keyword_weight)
    return proto.Request("POST", "/api/v1/search/hybrid", body=body)


def semantic_request(
    query: str,
    *,
    limit: Optional[int] = None,
    event_type: Optional[str] = None,
    min_similarity: Optional[float] = None,
) -> proto.Request:
    params: Dict[str, str] = {"query": query}
    if limit is not None:
        params["limit"] = str(limit)
    if event_type is not None:
        params["event_type"] = event_type
    if min_similarity is not None:
        params["min_similarity"] = str(min_similarity)
    return proto.Request("GET", "/api/v1/search/semantic", params=params)


def _raise_search_error(response: httpx.Response) -> None:
    try:
        body = response.json() if response.content else None
    except ValueError:
        body = None
    if not isinstance(body, dict) or body.get("error") not in SEARCH_CODES:
        return
    code = str(body["error"])
    message = str(body.get("message") or code)
    status = response.status_code
    if code == INDEX_BUILDING:
        retry_after = proto.parse_retry_after(response.headers.get("Retry-After"))
        raise SearchIndexBuildingError(message, status, retry_after, body)
    if code == "search_capacity":
        raise SearchCapacityError(message, status, body)
    if code == "search_unavailable":
        raise SearchUnavailableError(message, status, body)
    raise SearchError(code, message, status, body)


def parse_search(response: httpx.Response) -> SearchResult:
    if response.status_code >= 400:
        _raise_search_error(response)
    body = proto.parse_json(response)
    results = body.get("results") if isinstance(body, dict) else None
    return SearchResult(
        hits=[SearchHit.from_dict(hit) for hit in results or []],
        partial=response.headers.get("X-Allsource-Search-Partial", "").lower() == "true",
        mode=response.headers.get("X-Allsource-Search-Mode"),
    )

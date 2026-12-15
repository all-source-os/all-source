"""Search retry rules (ADR-023 section 6): index_building waits, capacity and unavailable raise, breaker untouched."""

from typing import Any, List

import pytest
from pytest_httpx import HTTPXMock

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    CircuitState,
    RetryConfig,
    SearchError,
    SearchIndexBuildingError,
    SearchUnavailableError,
)

BASE_URL = "http://localhost:3900"
HYBRID_URL = f"{BASE_URL}/api/v1/search/hybrid"
BUILDING = {"error": "index_building", "message": "still building"}


class Clock:
    """A clock that only moves when the client sleeps."""

    def __init__(self) -> None:
        self.now = 0.0
        self.sleeps: List[float] = []

    def __call__(self) -> float:
        return self.now

    def sleep(self, delay: float) -> None:
        self.sleeps.append(delay)
        self.now += delay

    async def async_sleep(self, delay: float) -> None:
        self.sleep(delay)


def make_client(clock: Clock, **options: Any) -> AllSourceClient:
    client = AllSourceClient(
        api_key="test-key",
        base_url=BASE_URL,
        retry=RetryConfig(max_retries=3),
        circuit_breaker_threshold=1,
        **options,
    )
    client._sleep = clock.sleep
    client._policy.clock = clock
    client._policy.breaker._clock = clock
    return client


def make_async_client(clock: Clock, **options: Any) -> AllSourceAsyncClient:
    client = AllSourceAsyncClient(
        api_key="test-key",
        base_url=BASE_URL,
        retry=RetryConfig(max_retries=3),
        circuit_breaker_threshold=1,
        **options,
    )
    client._sleep = clock.async_sleep
    client._policy.clock = clock
    client._policy.breaker._clock = clock
    return client


def building(httpx_mock: HTTPXMock, times: int) -> None:
    for _ in range(times):
        httpx_mock.add_response(
            url=HYBRID_URL, status_code=503, headers={"Retry-After": "2"}, json=BUILDING
        )


def test_index_building_is_waited_out_until_search_index_wait(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    building(httpx_mock, 4)
    client = make_client(clock, search_index_wait=6.0)
    with pytest.raises(SearchIndexBuildingError) as err:
        client.search_hybrid("x")
    assert clock.sleeps == [2.0, 2.0, 2.0]
    assert err.value.retry_after == 2.0
    assert str(err.value) == "still building"
    assert client.circuit_state() is CircuitState.CLOSED


def test_index_building_without_retry_after_waits_two_seconds(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    httpx_mock.add_response(url=HYBRID_URL, status_code=503, json=BUILDING)
    httpx_mock.add_response(url=HYBRID_URL, json={"results": [], "count": 0})
    result = make_client(clock).search_hybrid("x")
    assert clock.sleeps == [2.0]
    assert result.hits == [] and result.partial is False and result.mode is None


def test_search_unavailable_raises_at_once(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    httpx_mock.add_response(
        status_code=503, json={"error": "search_unavailable", "message": "no embedder"}
    )
    client = make_client(clock)
    with pytest.raises(SearchUnavailableError):
        client.search_semantic("x")
    assert clock.sleeps == []
    assert len(httpx_mock.get_requests()) == 1
    assert client.circuit_state() is CircuitState.CLOSED


def test_invalid_input_is_a_search_error_with_its_code(httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(
        status_code=400, json={"error": "invalid_input", "message": "empty query"}
    )
    with pytest.raises(SearchError) as err:
        make_client(Clock()).search_hybrid("")
    assert err.value.code == "invalid_input"
    assert err.value.status_code == 400


def test_a_failing_search_never_opens_the_breaker_for_ingest(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    building(httpx_mock, 1)
    for _ in range(4):
        httpx_mock.add_response(url=HYBRID_URL, status_code=502, json={"error": "bad_gateway"})
    httpx_mock.add_response(
        url=f"{BASE_URL}/api/v1/events",
        json={"event_id": "e1", "timestamp": "2026-12-15T00:00:00Z"},
    )
    client = make_client(clock, search_index_wait=0.0)
    with pytest.raises(SearchIndexBuildingError):
        client.search_hybrid("x")
    with pytest.raises(Exception):
        client.search_hybrid("x")
    assert client.circuit_state() is CircuitState.CLOSED
    client.ingest("note.created", "note:1", {})


def test_search_never_sends_tenant_id_and_omits_unset_parameters(httpx_mock: HTTPXMock) -> None:
    httpx_mock.add_response(json={"results": [], "count": 0})
    make_client(Clock()).search_semantic("late payment")
    request = httpx_mock.get_requests()[0]
    assert dict(request.url.params) == {"query": "late payment"}


async def test_async_index_building_then_hits(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    building(httpx_mock, 1)
    httpx_mock.add_response(
        url=HYBRID_URL,
        headers={"X-Allsource-Search-Partial": "true"},
        json={"results": [], "count": 0},
    )
    client = make_async_client(clock)
    result = await client.search_hybrid("x", limit=2)
    assert clock.sleeps == [2.0]
    assert result.partial is True
    assert client.circuit_state() is CircuitState.CLOSED
    await client.close()


async def test_async_search_unavailable_raises_at_once(httpx_mock: HTTPXMock) -> None:
    clock = Clock()
    httpx_mock.add_response(
        status_code=503, json={"error": "search_unavailable", "message": "no embedder"}
    )
    client = make_async_client(clock)
    with pytest.raises(SearchUnavailableError):
        await client.search_semantic("x")
    assert clock.sleeps == []
    assert client.circuit_state() is CircuitState.CLOSED
    await client.close()

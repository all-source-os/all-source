"""Retry, Core-restart ride-through, rate-limit fast-fail and the circuit breaker."""

from typing import Any, List

import httpx
import pytest
from pytest_httpx import HTTPXMock

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    AllSourceError,
    CircuitOpenError,
    CircuitState,
    RateLimitedError,
    RetryConfig,
    is_core_restarting,
)

BASE_URL = "http://localhost:3900"
QUERY_URL = f"{BASE_URL}/api/v1/events/query"
INGEST_URL = f"{BASE_URL}/api/v1/events"
EMPTY_PAGE = {"events": [], "count": 0}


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


def make_client(clock: Clock, window: float = 10.0, threshold: int = 2, **retry: Any) -> AllSourceClient:
    client = AllSourceClient(
        api_key="test-key",
        base_url=BASE_URL,
        retry=RetryConfig(base_delay=0.001, unavailable_window=window, **retry),
        circuit_breaker_threshold=threshold,
    )
    client._sleep = clock.sleep
    client._policy.clock = clock
    client._policy.breaker._clock = clock
    return client


def make_async_client(clock: Clock, window: float = 10.0, threshold: int = 2) -> AllSourceAsyncClient:
    client = AllSourceAsyncClient(
        api_key="test-key",
        base_url=BASE_URL,
        retry=RetryConfig(base_delay=0.001, unavailable_window=window),
        circuit_breaker_threshold=threshold,
    )
    client._sleep = clock.async_sleep
    client._policy.clock = clock
    client._policy.breaker._clock = clock
    return client


def refuse(httpx_mock: HTTPXMock, url: str, method: str, times: int, body: Any) -> None:
    for _ in range(times):
        httpx_mock.add_response(
            url=url, method=method, status_code=503, headers={"Retry-After": "1"}, json=body
        )


class TestRestartRideThrough:
    def test_a_read_waits_out_core_not_ready_more_times_than_max_retries(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        refuse(httpx_mock, QUERY_URL, "GET", 5, {"error": "not_ready"})
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)
        client = make_client(clock)

        client.query_events()

        assert len(httpx_mock.get_requests()) == 6
        assert clock.sleeps == [0.25, 0.5, 1.0, 2.0, 2.0]
        assert client.circuit_state() is CircuitState.CLOSED

    def test_a_write_is_resent_when_the_gateway_says_core_is_unavailable(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        refuse(httpx_mock, INGEST_URL, "POST", 5, {"error": "core_unavailable"})
        httpx_mock.add_response(
            url=INGEST_URL, method="POST", json={"event_id": "e-1", "timestamp": "2026-11-04T00:00:00Z"}
        )
        client = make_client(clock)

        event = client.ingest("sdk.test.created", "entity-1", {})

        assert event.id == "e-1"
        assert len(httpx_mock.get_requests()) == 6
        assert client.circuit_state() is CircuitState.CLOSED

    def test_the_query_service_refusal_shape_is_recognised(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        refuse(httpx_mock, QUERY_URL, "GET", 5, {"error": {"code": "core_unavailable", "message": "x"}})
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)

        make_client(clock).query_events()

        assert len(httpx_mock.get_requests()) == 6

    def test_a_read_waits_out_an_unreachable_egress_ledger(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        body = {"error": "egress_budget_unavailable", "reason": "ledger_unavailable"}
        refuse(httpx_mock, QUERY_URL, "GET", 5, body)
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)

        make_client(clock).query_events()

        assert len(httpx_mock.get_requests()) == 6

    def test_a_write_is_not_held_through_an_egress_ledger_outage(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        body = {"error": "egress_budget_unavailable", "reason": "ledger_unavailable"}
        httpx_mock.add_response(url=INGEST_URL, method="POST", status_code=503, json=body, is_reusable=True)
        client = make_client(clock, max_retries=0)

        with pytest.raises(AllSourceError) as err:
            client.ingest("sdk.test.created", "entity-1", {})

        assert err.value.is_egress_ledger_unavailable()
        assert len(httpx_mock.get_requests()) == 1, "Core may have run it"

    def test_a_restart_longer_than_the_window_fails_once_it_is_spent(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        httpx_mock.add_response(
            url=QUERY_URL, status_code=503, json={"error": "not_ready"}, is_reusable=True
        )
        client = make_client(clock, window=1.0)

        with pytest.raises(AllSourceError) as err:
            client.query_events()

        assert err.value.is_core_restarting()
        # 0.25 + 0.5 fit the 1s window, then the three ordinary retries.
        assert clock.sleeps[:2] == [0.25, 0.5]
        assert len(httpx_mock.get_requests()) == 1 + 2 + 3

    def test_a_zero_window_keeps_the_ordinary_retries(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        httpx_mock.add_response(
            url=QUERY_URL, status_code=503, json={"error": "not_ready"}, is_reusable=True
        )

        with pytest.raises(AllSourceError):
            make_client(clock, window=0.0).query_events()

        assert len(httpx_mock.get_requests()) == 4

    def test_other_server_errors_keep_the_retry_budget(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        httpx_mock.add_response(
            url=QUERY_URL, status_code=503, json={"error": "overloaded"}, is_reusable=True
        )

        with pytest.raises(AllSourceError) as err:
            make_client(clock, threshold=10).query_events()

        assert not err.value.is_core_restarting()
        assert err.value.is_server_error()
        assert len(httpx_mock.get_requests()) == 4, "max_retries 3 plus the first attempt"
        assert clock.sleeps == [0.001, 0.002, 0.004]

    def test_a_refused_connection_is_resent_until_core_listens(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        for _ in range(4):
            httpx_mock.add_exception(httpx.ConnectError("refused"), url=INGEST_URL, method="POST")
        httpx_mock.add_response(
            url=INGEST_URL, method="POST", json={"event_id": "e-2", "timestamp": "2026-11-04T00:00:00Z"}
        )
        client = make_client(clock)

        event = client.ingest("sdk.test.created", "entity-2", {})

        assert event.id == "e-2"
        assert clock.sleeps == [0.25, 0.5, 1.0, 2.0]
        assert client.circuit_state() is CircuitState.CLOSED

    def test_a_bad_gateway_is_not_a_restart(self) -> None:
        err = AllSourceError("core_unavailable", "bad gateway", 502, {"error": "core_unavailable"})
        assert not err.is_core_restarting(), "only a 503 says no handler ran"
        assert is_core_restarting(httpx.ConnectError("refused"))
        assert not is_core_restarting(httpx.ReadTimeout("slow"))

    async def test_the_async_client_rides_through_too(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        refuse(httpx_mock, QUERY_URL, "GET", 5, {"error": "not_ready"})
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)
        client = make_async_client(clock)

        await client.query_events()

        assert len(httpx_mock.get_requests()) == 6
        assert client.circuit_state() is CircuitState.CLOSED
        await client.close()


def refusal(httpx_mock: HTTPXMock, retry_after: str, scope: str, status: int = 429, reusable: bool = True) -> None:
    httpx_mock.add_response(
        url=QUERY_URL,
        status_code=status,
        headers={"Retry-After": retry_after},
        json={"error": "rate_limited", "scope": scope},
        is_reusable=reusable,
    )


class TestRateLimit:
    def test_retry_after_makes_one_attempt_then_fails_fast_without_the_network(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        refusal(httpx_mock, "3", "tenant")
        client = make_client(clock)

        with pytest.raises(RateLimitedError) as first:
            client.query_events()
        assert first.value.retry_after == 3.0
        assert first.value.scope == "tenant"
        assert len(httpx_mock.get_requests()) == 1, "a 429 is never retried in-client"

        clock.now += 1.0
        for _ in range(5):
            with pytest.raises(RateLimitedError) as err:
                client.query_events()
            assert err.value.retry_after == pytest.approx(2.0)
            assert err.value.scope == "tenant"
            assert err.value.is_rate_limited()
        assert len(httpx_mock.get_requests()) == 1, "calls inside Retry-After stay offline"
        assert client.circuit_state() is CircuitState.CLOSED

    def test_repeated_429s_never_open_the_breaker(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        refusal(httpx_mock, "0", "global_fair_share")
        client = make_client(clock)

        for _ in range(6):
            with pytest.raises(RateLimitedError):
                client.query_events()

        assert len(httpx_mock.get_requests()) == 6
        assert client.circuit_state() is CircuitState.CLOSED

    def test_calls_resume_once_retry_after_has_passed(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        refusal(httpx_mock, "1", "tenant", reusable=False)
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)
        client = make_client(clock)

        with pytest.raises(RateLimitedError):
            client.query_events()
        clock.now += 1.1
        client.query_events()

        assert len(httpx_mock.get_requests()) == 2

    def test_a_503_with_a_scope_is_a_refusal_and_a_bare_503_is_a_failure(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        httpx_mock.add_response(
            url=QUERY_URL,
            status_code=503,
            headers={"Retry-After": "2"},
            json={"error": "egress_capacity_unavailable", "scope": "global"},
        )
        client = make_client(clock, max_retries=1)
        with pytest.raises(RateLimitedError) as err:
            client.query_events()
        assert err.value.retry_after == 2.0 and err.value.scope == "global"
        assert err.value.is_rate_limited() and not err.value.is_server_error()
        assert len(httpx_mock.get_requests()) == 1

        bare_url = "http://bare:3900/api/v1/events/query"
        httpx_mock.add_response(url=bare_url, status_code=503, json={"error": "down"}, is_reusable=True)
        bare = AllSourceClient(api_key="k", base_url="http://bare:3900", retry=RetryConfig(max_retries=1))
        bare._sleep = clock.sleep
        with pytest.raises(AllSourceError) as failure:
            bare.query_events()
        assert failure.value.is_server_error()
        assert len(httpx_mock.get_requests(url=bare_url)) == 2, "a bare 503 keeps its retry"


class TestCircuitBreaker:
    def test_consecutive_failures_open_the_breaker_and_it_fails_fast(
        self, httpx_mock: HTTPXMock
    ) -> None:
        clock = Clock()
        httpx_mock.add_response(url=QUERY_URL, status_code=500, json={"error": "boom"}, is_reusable=True)
        client = make_client(clock, threshold=2, max_retries=0)

        for _ in range(2):
            with pytest.raises(AllSourceError):
                client.query_events()
        assert client.circuit_state() is CircuitState.OPEN

        with pytest.raises(CircuitOpenError) as err:
            client.query_events()
        assert err.value.is_circuit_open()
        assert err.value.retry_after_secs == 30
        assert len(httpx_mock.get_requests()) == 2

    def test_half_open_admits_one_probe_whose_success_closes_it(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        httpx_mock.add_response(url=QUERY_URL, status_code=500, json={"error": "boom"})
        httpx_mock.add_response(url=QUERY_URL, status_code=500, json={"error": "boom"})
        httpx_mock.add_response(url=QUERY_URL, json=EMPTY_PAGE)
        client = make_client(clock, threshold=2, max_retries=0)
        for _ in range(2):
            with pytest.raises(AllSourceError):
                client.query_events()

        clock.now += 30.0
        assert client.circuit_state() is CircuitState.HALF_OPEN
        probe = client._policy.breaker.acquire()
        assert probe
        with pytest.raises(CircuitOpenError):
            client._policy.breaker.acquire()
        client._policy.breaker.release(probe)

        client.query_events()
        assert client.circuit_state() is CircuitState.CLOSED

    def test_a_probe_is_one_request_not_one_plus_its_retries(self, httpx_mock: HTTPXMock) -> None:
        clock = Clock()
        httpx_mock.add_response(url=QUERY_URL, status_code=500, json={"error": "boom"}, is_reusable=True)
        client = make_client(clock, threshold=1, max_retries=0)
        with pytest.raises(AllSourceError):
            client.query_events()
        clock.now += 30.0
        client._policy.config = RetryConfig(max_retries=3, base_delay=0.001)

        with pytest.raises(AllSourceError):
            client.query_events()

        assert len(httpx_mock.get_requests()) == 2
        assert client.circuit_state() is CircuitState.OPEN

    def test_client_errors_do_not_count(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(url=QUERY_URL, status_code=400, json={"error": "bad"}, is_reusable=True)
        client = make_client(Clock(), threshold=1)

        for _ in range(3):
            with pytest.raises(AllSourceError) as err:
                client.query_events()
            assert err.value.is_bad_request() and not err.value.is_retryable()

        assert len(httpx_mock.get_requests()) == 3
        assert client.circuit_state() is CircuitState.CLOSED


class TestRetryConfig:
    def test_defaults_match_the_rust_sdk(self) -> None:
        config = RetryConfig()
        assert (config.max_retries, config.base_delay, config.backoff_factor) == (3, 0.2, 2.0)
        assert (config.max_delay, config.unavailable_window) == (10.0, 20.0)

    def test_queues_never_retry_at_the_client_layer(self, httpx_mock: HTTPXMock) -> None:
        # Queue requests go through `_send_queue`, which is one attempt by contract.
        httpx_mock.add_response(status_code=503, json={"error": "not_ready"})
        client = make_client(Clock())
        from allsource_client._queue_core import QueueRequest

        response = client._send_queue(QueueRequest("GET", "/api/v1/views/queue_q", {}, {}))

        assert response.status_code == 503
        assert len(httpx_mock.get_requests()) == 1

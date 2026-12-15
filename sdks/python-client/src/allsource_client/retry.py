"""Retry, Core-restart ride-through and circuit breaking for the sync and async clients.

`RetryPolicy.begin` opens one call; the client sends, then hands each answer or
transport failure to the run, which returns the delay before resending or
`None` to deliver it. Nothing here performs I/O or sleeps.
"""

from __future__ import annotations

import enum
import threading
import time
from dataclasses import dataclass
from typing import Callable, Optional, Tuple

import httpx

from allsource_client._protocol import parse_retry_after
from allsource_client._search import DEFAULT_INDEX_BUILDING_RETRY, INDEX_BUILDING, SEARCH_CODES
from allsource_client.types import (
    AllSourceError,
    CircuitOpenError,
    RateLimitedError,
    RETRYABLE_STATUSES,
    error_code,
    is_rate_limit_refusal,
    refusal_scope,
)

RESTART_FIRST_DELAY = 0.25
RESTART_MAX_DELAY = 2.0
IDEMPOTENT_METHODS = frozenset({"GET", "HEAD", "OPTIONS"})


@dataclass(frozen=True)
class RetryConfig:
    """How a call resends after a transient failure. Durations are seconds.

    `unavailable_window` bounds how long a call keeps resending while Core is
    restarting (a refused connection, or `503 not_ready` / `core_unavailable`;
    for reads also `503 egress_budget_unavailable` with reason
    `ledger_unavailable`). Those resends count against neither `max_retries`
    nor the circuit breaker; once the window is spent the ordinary retries
    follow. The last resend can finish up to one request timeout after it.
    """

    max_retries: int = 3
    base_delay: float = 0.2
    backoff_factor: float = 2.0
    max_delay: float = 10.0
    unavailable_window: float = 20.0


class CircuitState(enum.Enum):
    CLOSED = "closed"
    OPEN = "open"
    HALF_OPEN = "half_open"


class CircuitBreaker:
    """Trips after `failure_threshold` consecutive failures.

    While open, calls fail fast. After `recovery_timeout` seconds it is half-open
    and admits exactly one probe; the probe's success closes it, its failure
    reopens it.
    """

    def __init__(
        self,
        failure_threshold: int = 5,
        recovery_timeout: float = 30.0,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._threshold = failure_threshold
        self._recovery = recovery_timeout
        self._clock = clock
        self._failures = 0
        self._last_failure = 0.0
        self._probe_in_flight = False
        self._lock = threading.Lock()

    def state(self) -> CircuitState:
        with self._lock:
            return self._state()

    def _state(self) -> CircuitState:
        if self._failures < self._threshold:
            return CircuitState.CLOSED
        if self._clock() - self._last_failure >= self._recovery:
            return CircuitState.HALF_OPEN
        return CircuitState.OPEN

    def acquire(self) -> bool:
        """Admit a call; True when it is the half-open probe. Raises `CircuitOpenError`."""
        with self._lock:
            state = self._state()
            if state is CircuitState.CLOSED:
                return False
            if state is CircuitState.HALF_OPEN and not self._probe_in_flight:
                self._probe_in_flight = True
                return True
            if state is CircuitState.HALF_OPEN:
                raise CircuitOpenError(1)
            remaining = self._recovery - (self._clock() - self._last_failure)
            raise CircuitOpenError(max(int(remaining), 1))

    def release(self, probe: bool) -> None:
        if probe:
            with self._lock:
                self._probe_in_flight = False

    def record_success(self) -> None:
        with self._lock:
            self._failures = 0

    def record_failure(self) -> None:
        with self._lock:
            self._failures += 1
            self._last_failure = self._clock()


def is_core_restarting(error: BaseException) -> bool:
    """True when Core is restarting and no handler can have run: resending is safe for any method."""
    if isinstance(error, httpx.ConnectError):
        return True
    return isinstance(error, AllSourceError) and error.is_core_restarting()


class RetryPolicy:
    """The retry configuration, breaker and pending rate-limit refusal one client shares."""

    def __init__(
        self,
        config: RetryConfig,
        breaker: CircuitBreaker,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self.config = config
        self.breaker = breaker
        self.clock = clock
        self._not_before: Optional[Tuple[float, int, Optional[str]]] = None
        self._lock = threading.Lock()

    def begin(self, method: str) -> RetryRun:
        """Open one call. Raises `RateLimitedError` inside a `Retry-After`, `CircuitOpenError` when open."""
        self._check_rate_limit()
        probe = self.breaker.acquire()
        return RetryRun(self, method.upper() in IDEMPOTENT_METHODS, probe)

    def begin_search(self, method: str, index_wait: float) -> RetryRun:
        """Open one search call (ADR-023 section 6).

        `503 index_building` is resent after `Retry-After` (default 2 s) until
        `index_wait` seconds have passed; every other search code is delivered
        at once. The breaker is neither consulted nor fed, so a building index
        never blocks the same client's ingest.
        """
        self._check_rate_limit()
        return RetryRun(self, method.upper() in IDEMPOTENT_METHODS, False, index_wait)

    def forget_rate_limit(self) -> None:
        """Drop a pending refusal; for a caller that has itself waited out `Retry-After`."""
        with self._lock:
            self._not_before = None

    def _check_rate_limit(self) -> None:
        with self._lock:
            if self._not_before is None:
                return
            until, status, scope = self._not_before
            now = self.clock()
            if now >= until:
                self._not_before = None
                return
        raise RateLimitedError(
            "rate_limited",
            f"rate limited (scope: {scope or 'unknown'}), retry after {until - now:.3f}s",
            status,
            retry_after=until - now,
            scope=scope,
        )

    def _note_rate_limit(self, retry_after: float, status: int, scope: Optional[str]) -> None:
        with self._lock:
            self._not_before = (self.clock() + retry_after, status, scope)


class RetryRun:
    """One call's attempts. Call `close` when done, whatever the outcome."""

    def __init__(
        self,
        policy: RetryPolicy,
        idempotent: bool,
        probe: bool,
        index_wait: Optional[float] = None,
    ) -> None:
        self._policy = policy
        self._index_wait = index_wait
        self._idempotent = idempotent
        self._probe = probe
        self._max_retries = 0 if probe else policy.config.max_retries
        self._started = policy.clock()
        self._restart_delay = RESTART_FIRST_DELAY
        self._attempt = 0

    def close(self) -> None:
        self._policy.breaker.release(self._probe)

    def answered(self, response: httpx.Response) -> Optional[float]:
        """Seconds to wait before resending, or `None` to deliver `response`."""
        status = response.status_code
        if status < 400:
            self._success()
            return None
        body = _json(response)
        scope = refusal_scope(body)
        if is_rate_limit_refusal(status, scope):
            retry_after = parse_retry_after(response.headers.get("Retry-After"))
            if retry_after:
                self._policy._note_rate_limit(retry_after, status, scope)
            return None
        code = error_code(body) if status == 503 else None
        if self._index_wait is not None and error_code(body) in SEARCH_CODES:
            return self._index_building(response) if code == INDEX_BUILDING else None
        restarting = code in ("not_ready", "core_unavailable")
        ledger = (
            code == "egress_budget_unavailable"
            and isinstance(body, dict)
            and body.get("reason") == "ledger_unavailable"
        )
        delay = self._ride_through(restarting or (self._idempotent and ledger))
        if delay is not None:
            return delay
        if status in RETRYABLE_STATUSES:
            delay = self._backoff()
            if delay is not None:
                return delay
        if status >= 500:
            self._failure()
        return None

    def failed(self, error: httpx.TransportError) -> Optional[float]:
        """Seconds to wait before resending, or `None` to raise `error`."""
        delay = self._ride_through(isinstance(error, httpx.ConnectError))
        if delay is None:
            delay = self._backoff()
        if delay is None:
            self._failure()
        return delay

    def _index_building(self, response: httpx.Response) -> Optional[float]:
        assert self._index_wait is not None
        delay = parse_retry_after(response.headers.get("Retry-After"))
        if delay is None:
            delay = DEFAULT_INDEX_BUILDING_RETRY
        elapsed = self._policy.clock() - self._started
        return delay if elapsed + delay <= self._index_wait else None

    def _success(self) -> None:
        if self._index_wait is None:
            self._policy.breaker.record_success()

    def _failure(self) -> None:
        if self._index_wait is None:
            self._policy.breaker.record_failure()

    def _ride_through(self, restarting: bool) -> Optional[float]:
        if self._probe or not restarting:
            return None
        delay = self._restart_delay
        elapsed = self._policy.clock() - self._started
        if elapsed + delay > self._policy.config.unavailable_window:
            return None
        self._restart_delay = min(delay * 2, RESTART_MAX_DELAY)
        return delay

    def _backoff(self) -> Optional[float]:
        if self._attempt >= self._max_retries:
            return None
        self._failure()
        self._attempt += 1
        config = self._policy.config
        return float(min(config.base_delay * config.backoff_factor ** (self._attempt - 1), config.max_delay))


def _json(response: httpx.Response) -> object:
    try:
        return response.json() if response.content else None
    except ValueError:
        return None

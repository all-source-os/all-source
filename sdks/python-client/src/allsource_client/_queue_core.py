"""Work queue logic shared by the sync and async clients, with no I/O of its own.

Every operation is a generator that yields effects (`Send`, `Sleep`, `EnsureView`,
`Deliver`) and receives their results; `queue.py` and `async_queue.py` carry them
out. A transport failure is thrown back into the generator at the `Send` that
caused it, so both clients run exactly the same decisions.
"""

from __future__ import annotations

import json
import logging
import math
import re
import secrets
import threading
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from email.utils import parsedate_to_datetime
from typing import (
    Any,
    Callable,
    Dict,
    Generator,
    List,
    Mapping,
    Optional,
    Tuple,
    Union,
)

import httpx

from allsource_client import _protocol as proto
from allsource_client.types import (
    AllSourceError,
    AlreadyEnqueued,
    EventRejected,
    InvalidQueueInput,
    ItemNotOpen,
    LeaseLost,
    NotModified,
    OutcomeUnknown,
    PayloadTooLarge,
    QueueDefinitionMismatch,
    QuotaExceeded,
    ViewInfo,
    ViewNotDefined,
    ViewsDisabled,
)

log = logging.getLogger("allsource_client.queue")

NAME = re.compile(r"[a-z][a-z0-9_]{0,41}")
LANE = re.compile(r"[a-z0-9_]{1,32}")
WORKER = re.compile(r"[A-Za-z0-9_.-]{1,64}")
ULID = re.compile(r"[0-9A-HJKMNP-TV-Z]{26}")
RANK = re.compile(r"[0-9]{9}")
_TIMESTAMP = re.compile(
    r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})$"
)
_DELTA_SECONDS = re.compile(r"^\d+$")

STATES = (
    "enqueued",
    "claimed",
    "released",
    "completed",
    "retry_scheduled",
    "dead_lettered",
    "expired",
    "dismissed",
)
TERMINAL = frozenset({"completed", "dead_lettered", "expired", "dismissed"})
WAITING = frozenset({"enqueued", "released", "retry_scheduled"})
NAMED_REFUSALS = frozenset(
    {"archive_index_incomplete", "archive_hydration_refused", "archive_budget_exceeded", "not_ready"}
)

PAYLOAD_LIMIT = 4096
REASON_LIMIT = 1024
REF_LIMIT = 256
MAX_RANK = 999_999_999
DEFAULT_RANK = 500_000_000
LIST_LIMIT = 50
MAX_PAGE_LIMIT = 500
SWEEP_PAGE_LIMIT = 500
CHANGES_LIMIT = 100
MAX_WAIT_SECONDS = 20
WAIT_GRACE_SECONDS = 10.0
MAX_SENDS = 3
PROGRESS_WINDOW = timedelta(seconds=60)
MAX_RETRY_AFTER = timedelta(seconds=60)
MAX_BACKOFF_MS = 20_000
BACKOFF_BASE_MS = 250
NEWEST_EVENTS = 3
OUTCOME_EVENTS = 5

_EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
_CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


class _Unset:
    pass


UNSET = _Unset()


# --- Effects ---


@dataclass(frozen=True)
class QueueRequest:
    method: str
    path: str
    params: Dict[str, str]
    headers: Dict[str, str]
    content: Optional[bytes] = None
    timeout: Optional[float] = None


@dataclass(frozen=True)
class Send:
    request: QueueRequest
    shared: bool = False


@dataclass(frozen=True)
class Sleep:
    delay: timedelta


@dataclass(frozen=True)
class EnsureView:
    pass


@dataclass(frozen=True)
class Deliver:
    job: JobState


Effect = Union[Send, Sleep, EnsureView, Deliver]
Op = Generator[Effect, Any, Any]


# --- Results ---


@dataclass(frozen=True)
class QueueEnqueued:
    """What `enqueue` returns: the 26-character item id and the version written."""

    id: str
    version: int


@dataclass(frozen=True)
class SweepResult:
    expired: int


@dataclass(frozen=True)
class QueueRow:
    """One open item of a queue view. Rows never carry `data`; `Job.data()` reads it."""

    id: str
    entity_id: str
    key: str
    lane: str
    rank: int
    status: str
    seq: int
    attempts: int
    ref: Optional[str] = None
    worker: Optional[str] = None
    lease_until: Optional[datetime] = None
    not_before: Optional[datetime] = None
    expires_at: Optional[datetime] = None
    enqueued_at: Optional[datetime] = None
    updated_at: Optional[datetime] = None
    last_error: Optional[str] = None

    @property
    def rank_text(self) -> str:
        return f"{self.rank:09d}"


@dataclass(frozen=True)
class QueuePage:
    rows: List[QueueRow]
    next: Optional[str]
    revision: int
    etag: Optional[str] = None
    dropped: int = 0


@dataclass
class JobState:
    """A claim this process holds. `version` only ever comes from its own successful appends."""

    id: str
    entity_id: str
    lane: str
    rank_text: str
    version: int
    attempt: int
    worker: str
    lease_until: datetime
    last_write: datetime
    row: QueueRow
    held: bool = True
    lost: bool = False
    data: Any = UNSET
    progress_at: Optional[datetime] = None
    pending: Any = UNSET
    extend_retry: Optional[datetime] = None
    extend_error: Optional[Exception] = None


@dataclass
class _Append:
    item: str
    event_type: str
    entity_id: str
    expected_version: Optional[int]
    body: bytes
    worker: Optional[str] = None
    lease_until: Optional[str] = None

    @property
    def seq(self) -> int:
        return (self.expected_version or 0) + 1


# --- Pure helpers ---


def encode(value: Any) -> bytes:
    """Compact JSON, UTF-8, no HTML or `\\u` escaping: the payload measure and the wire bytes."""
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode("utf-8")


def utc(moment: datetime) -> datetime:
    if moment.tzinfo is None:
        return moment.replace(tzinfo=timezone.utc)
    return moment.astimezone(timezone.utc)


def format_ts(moment: datetime) -> str:
    moment = utc(moment)
    return f"{moment:%Y-%m-%dT%H:%M:%S}.{moment.microsecond // 1000:03d}Z"


def parse_ts(value: Any) -> Optional[datetime]:
    if not isinstance(value, str):
        return None
    match = _TIMESTAMP.match(value)
    if match is None:
        return None
    year, month, day, hour, minute, second, fraction, zone = match.groups()
    micro = int((fraction or "0")[:6].ljust(6, "0"))
    try:
        if zone == "Z":
            tz = timezone.utc
        else:
            sign = 1 if zone[0] == "+" else -1
            tz = timezone(sign * timedelta(hours=int(zone[1:3]), minutes=int(zone[4:6])))
        moment = datetime(
            int(year), int(month), int(day), int(hour), int(minute), int(second), micro, tz
        )
    except ValueError:
        return None
    return utc(moment)


def cut_reason(reason: str) -> str:
    """The longest prefix of whole UTF-8 characters that is at most 1,024 bytes."""
    raw = reason.encode("utf-8")
    if len(raw) <= REASON_LIMIT:
        return reason
    return raw[:REASON_LIMIT].decode("utf-8", errors="ignore")


def encode_ulid(value: int) -> str:
    chars = []
    for _ in range(26):
        chars.append(_CROCKFORD[value & 31])
        value >>= 5
    return "".join(reversed(chars))


class UlidSource:
    """Monotonic ULIDs: within one millisecond, the previous random part plus one."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._last_ms = -1
        self._last_random = 0

    def next(self, now: datetime) -> str:
        ms = max((utc(now) - _EPOCH) // timedelta(milliseconds=1), 0) & ((1 << 48) - 1)
        with self._lock:
            if ms <= self._last_ms:
                ms = self._last_ms
                rand = self._last_random + 1
                if rand >= 1 << 80:
                    ms += 1
                    rand = int.from_bytes(secrets.token_bytes(10), "big")
            else:
                rand = int.from_bytes(secrets.token_bytes(10), "big")
            self._last_ms, self._last_random = ms, rand
        return encode_ulid((ms << 80) | rand)


ULIDS = UlidSource()


def default_random() -> float:
    return (int.from_bytes(secrets.token_bytes(7), "big") >> 3) / float(1 << 53)


def retry_after(value: Optional[str], now: datetime) -> Optional[timedelta]:
    """Integer seconds or an HTTP date relative to `now`, capped at 60 s; anything else is `None`."""
    if value is None:
        return None
    value = value.strip()
    if _DELTA_SECONDS.match(value):
        return min(timedelta(seconds=int(value)), MAX_RETRY_AFTER)
    try:
        when = parsedate_to_datetime(value)
    except (TypeError, ValueError, IndexError):
        return None
    if when is None:
        return None
    delay = utc(when) - utc(now)
    return min(max(delay, timedelta(0)), MAX_RETRY_AFTER)


def backoff(failures: int, random: Callable[[], float]) -> timedelta:
    """Full jitter: `floor(random() * min(20000, 250 * 2^n))` milliseconds."""
    ceiling = min(MAX_BACKOFF_MS, BACKOFF_BASE_MS * 2 ** min(failures, 32))
    return timedelta(milliseconds=math.floor(random() * ceiling))


def queue_definition(name: str) -> Dict[str, Any]:
    """The `queue_<name>` view, exactly as the design specifies it."""
    item = f"queue.{name}.item."
    return {
        "source": {"prefixes": [item]},
        "key": "{payload.lane}:{payload.rank}:{entity_id}",
        "ops": [
            {
                "on": item,
                "status": {
                    "field": "status",
                    "from": "suffix",
                    "initial": ["enqueued"],
                    "on_reject": "skip_event",
                    "transitions": {
                        "enqueued": ["claimed", "expired", "dismissed"],
                        "claimed": [
                            "released",
                            "completed",
                            "retry_scheduled",
                            "dead_lettered",
                            "expired",
                            "dismissed",
                        ],
                        "released": ["claimed", "expired", "dismissed"],
                        "retry_scheduled": ["claimed", "expired", "dismissed"],
                    },
                },
            },
            {"on": item, "set": {"seq": "payload.seq", "updated_at": "timestamp"}},
            {
                "on": f"{item}enqueued",
                "set": {
                    "lane": "payload.lane",
                    "rank": "payload.rank",
                    "ref": "payload.ref",
                    "enqueued_at": "timestamp",
                    "expires_at": "payload.expires_at",
                    "attempts": {"literal": 0},
                },
            },
            {
                "on": f"{item}claimed",
                "set": {
                    "worker": "payload.worker",
                    "lease_until": "payload.lease_until",
                    "attempts": "payload.attempt",
                },
            },
            {"on": f"{item}released", "unset": ["worker", "lease_until"]},
            {
                "on": f"{item}retry_scheduled",
                "set": {"not_before": "payload.not_before", "last_error": "payload.reason"},
            },
            {"on": f"{item}retry_scheduled", "unset": ["worker", "lease_until"]},
            {"on": f"{item}completed", "delete": True},
            {"on": f"{item}dead_lettered", "delete": True},
            {"on": f"{item}expired", "delete": True},
            {"on": f"{item}dismissed", "delete": True},
        ],
    }


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _error_code(response: httpx.Response) -> str:
    body = proto._body(response)
    if isinstance(body, dict):
        error = body.get("error")
        if isinstance(error, dict):
            return str(error.get("code", ""))
        if isinstance(error, str):
            return error
    return ""


def _error_detail(response: httpx.Response) -> str:
    body = proto._body(response)
    if isinstance(body, dict):
        error = body.get("error")
        if isinstance(error, dict):
            return str(error.get("message") or error.get("detail") or error.get("code") or "")
        return str(body.get("detail") or body.get("message") or error or "")
    return response.text


def _quota(status: int, code: str) -> bool:
    return status == 402 or (status == 429 and code == "quota_exceeded")


def check_read(response: httpx.Response) -> None:
    """`QuotaExceeded` for a spent quota, else the client's usual typed error."""
    if _quota(response.status_code, _error_code(response)):
        raise QuotaExceeded(response.status_code, proto._body(response))
    proto.raise_for_status(response)


def _events(response: httpx.Response) -> List[Dict[str, Any]]:
    body = proto._data(proto._body(response))
    items = body.get("events", []) if isinstance(body, dict) else body
    if not isinstance(items, list):
        return []
    return [item for item in items if isinstance(item, dict)]


def _timedelta(field_name: str, value: Any, *, positive: bool) -> timedelta:
    if not isinstance(value, timedelta):
        raise InvalidQueueInput(field_name, "must be a datetime.timedelta")
    if value < timedelta(0) or (positive and value == timedelta(0)):
        raise InvalidQueueInput(field_name, "must be positive" if positive else "must not be negative")
    return value


def _count(field_name: str, value: Any, low: int, high: Optional[int] = None) -> int:
    if not _is_int(value) or value < low or (high is not None and value > high):
        bound = f"{low}..{high}" if high is not None else f"at least {low}"
        raise InvalidQueueInput(field_name, f"must be an integer {bound}")
    return int(value)


class QueueCore:
    """One queue's rules and state machine; every method that talks to Core is a generator."""

    def __init__(
        self,
        name: str,
        *,
        shared: Any,
        lanes: Optional[List[str]],
        lease: timedelta,
        max_age: timedelta,
        max_attempts: int,
        retry_backoff: timedelta,
        clock_skew: timedelta,
        define_view: bool,
        page_limit: int,
        max_pages_per_scan: int,
        clock: Optional[Callable[[], datetime]],
        new_id: Optional[Callable[[], str]],
        start_offset: Optional[Callable[[int], int]],
        random: Optional[Callable[[], float]],
    ) -> None:
        validate_name(name)
        lanes = ["default"] if lanes is None else list(lanes)
        if not lanes:
            raise InvalidQueueInput("lanes", "must list at least one lane")
        for lane in lanes:
            if not isinstance(lane, str) or not LANE.fullmatch(lane):
                raise InvalidQueueInput("lanes", f"{lane!r} must match ^[a-z0-9_]{{1,32}}$")
        if len(set(lanes)) != len(lanes):
            raise InvalidQueueInput("lanes", "must not repeat a lane")
        self.name = name
        self.shared = shared
        self.lanes = lanes
        self.lease = _timedelta("lease", lease, positive=True)
        self.max_age = _timedelta("max_age", max_age, positive=True)
        self.max_attempts = _count("max_attempts", max_attempts, 1)
        self.retry_backoff = _timedelta("retry_backoff", retry_backoff, positive=False)
        self.clock_skew = _timedelta("clock_skew", clock_skew, positive=False)
        self.define_view = bool(define_view)
        self.page_limit = _count("page_limit", page_limit, 1, MAX_PAGE_LIMIT)
        self.max_pages_per_scan = _count("max_pages_per_scan", max_pages_per_scan, 1)
        self.clock: Callable[[], datetime] = clock or (lambda: datetime.now(timezone.utc))
        self.random: Callable[[], float] = random or default_random
        self.new_id: Callable[[], str] = new_id or (lambda: ULIDS.next(self.now()))
        self.start_offset: Callable[[int], int] = start_offset or (
            lambda n: math.floor(self.random() * min(n, 4))
        )
        self.view = f"queue_{name}"
        self.caller = f"queue.{name}"
        self.item_types = f"queue.{name}.item."
        self.definition = queue_definition(name)
        self.default_lane = "default" if "default" in lanes else lanes[0]

    def now(self) -> datetime:
        return utc(self.clock())

    # --- Requests ---

    def _request(
        self,
        method: str,
        path: str,
        params: Optional[Dict[str, str]] = None,
        headers: Optional[Dict[str, str]] = None,
        content: Optional[bytes] = None,
        timeout: Optional[float] = None,
    ) -> QueueRequest:
        all_headers = {"X-Allsource-Caller": self.caller}
        all_headers.update(headers or {})
        return QueueRequest(method, path, params or {}, all_headers, content, timeout)

    def _view_path(self) -> str:
        return f"/api/v1/views/{self.view}"

    def _page_request(self, lane: str, after: Optional[str], limit: int) -> QueueRequest:
        params = {"prefix": f"{lane}:", "limit": str(limit)}
        if after is not None:
            params["after"] = after
        return self._request("GET", f"{self._view_path()}/entities", params)

    def _strong_read(self, params: Dict[str, str]) -> QueueRequest:
        return self._request("GET", "/api/v1/events/query", params, {"X-Consistency": "strong"})

    def _append(
        self,
        item: str,
        state: str,
        expected_version: int,
        payload: Dict[str, Any],
        *,
        worker: Optional[str] = None,
        lease_until: Optional[str] = None,
    ) -> _Append:
        event_type = f"{self.item_types}{state}"
        entity_id = f"queue:{self.name}:item:{item}"
        body = encode(
            {
                "event_type": event_type,
                "entity_id": entity_id,
                "expected_version": expected_version,
                "payload": payload,
            }
        )
        return _Append(item, event_type, entity_id, expected_version, body, worker, lease_until)

    # --- Inputs ---

    def _lane(self, lane: Any) -> str:
        if not isinstance(lane, str) or not LANE.fullmatch(lane):
            raise InvalidQueueInput("lane", "must match ^[a-z0-9_]{1,32}$")
        if lane not in self.lanes:
            raise InvalidQueueInput("lane", f"{lane!r} is not one of this queue's lanes")
        return lane

    @staticmethod
    def _rank(rank: Any) -> str:
        if rank is None:
            rank = DEFAULT_RANK
        if not _is_int(rank) or not 0 <= rank <= MAX_RANK:
            raise InvalidQueueInput("rank", f"must be an integer 0..{MAX_RANK}")
        return f"{rank:09d}"

    @staticmethod
    def _ref(ref: Any) -> str:
        if not isinstance(ref, str) or len(ref.encode("utf-8")) > REF_LIMIT:
            raise InvalidQueueInput("ref", f"must be a string of at most {REF_LIMIT} bytes")
        return ref

    @staticmethod
    def _object(field_name: str, value: Any) -> Dict[str, Any]:
        if not isinstance(value, Mapping):
            raise InvalidQueueInput(field_name, "must be a JSON object")
        result: Dict[str, Any] = dict(value)
        try:
            encode(result)
        except (TypeError, ValueError) as err:
            raise InvalidQueueInput(field_name, f"must be JSON-serializable: {err}") from None
        return result

    @staticmethod
    def _reason(reason: Any) -> str:
        if not isinstance(reason, str):
            raise InvalidQueueInput("reason", "must be a string")
        return cut_reason(reason)

    @staticmethod
    def _measure(payload: Dict[str, Any]) -> None:
        size = len(encode(payload))
        if size > PAYLOAD_LIMIT:
            raise PayloadTooLarge(size, PAYLOAD_LIMIT)

    # --- Rows ---

    def parse_row(self, raw: Any) -> Optional[QueueRow]:
        """A row that fails its binding is dropped, never coerced."""
        if not isinstance(raw, dict):
            return None
        key, state = raw.get("key"), raw.get("state")
        if not isinstance(key, str) or not isinstance(state, dict):
            return None
        lane, rank, status = state.get("lane"), state.get("rank"), state.get("status")
        seq: Any = state.get("seq")
        attempts: Any = state.get("attempts")
        if not isinstance(lane, str) or not LANE.fullmatch(lane):
            return None
        if not isinstance(rank, str) or not RANK.fullmatch(rank):
            return None
        if not _is_int(seq) or int(seq) < 1 or not isinstance(status, str):
            return None
        prefix = f"{lane}:{rank}:"
        item_prefix = f"queue:{self.name}:item:"
        entity_id = key[len(prefix):] if key.startswith(prefix) else ""
        item = entity_id[len(item_prefix):] if entity_id.startswith(item_prefix) else ""
        if not ULID.fullmatch(item):
            return None
        ref, worker, last_error = state.get("ref"), state.get("worker"), state.get("last_error")
        return QueueRow(
            id=item,
            entity_id=entity_id,
            key=key,
            lane=lane,
            rank=int(rank),
            status=status,
            seq=int(seq),
            attempts=int(attempts) if _is_int(attempts) else 0,
            ref=ref if isinstance(ref, str) else None,
            worker=worker if isinstance(worker, str) else None,
            lease_until=parse_ts(state.get("lease_until")),
            not_before=parse_ts(state.get("not_before")),
            expires_at=parse_ts(state.get("expires_at")),
            enqueued_at=parse_ts(state.get("enqueued_at")),
            updated_at=parse_ts(state.get("updated_at")),
            last_error=last_error if isinstance(last_error, str) else None,
        )

    def _page(self, response: httpx.Response) -> QueuePage:
        body = proto._body(response)
        body = body if isinstance(body, dict) else {}
        raw_rows = body.get("rows") or []
        rows = [row for row in (self.parse_row(raw) for raw in raw_rows) if row is not None]
        dropped = len(raw_rows) - len(rows)
        if dropped:
            log.warning("view %s: dropped %d rows that failed their binding", self.view, dropped)
        next_key = body.get("next")
        revision: Any = body.get("revision")
        return QueuePage(
            rows=rows,
            next=next_key if isinstance(next_key, str) else None,
            revision=int(revision) if _is_int(revision) else 0,
            etag=response.headers.get("ETag"),
            dropped=dropped,
        )

    def _lapsed(self, row: QueueRow, now: datetime) -> bool:
        return row.lease_until is None or row.lease_until + self.clock_skew < now

    def claimable(self, row: QueueRow, now: datetime) -> bool:
        if row.expires_at is not None and row.expires_at <= now:
            return False
        if row.status in WAITING:
            return row.not_before is None or row.not_before <= now
        if row.status == "claimed":
            return self._lapsed(row, now)
        return False

    def _times(self, row: QueueRow) -> List[datetime]:
        times = [t for t in (row.not_before, row.expires_at) if t is not None]
        if row.status == "claimed" and row.lease_until is not None:
            times.append(row.lease_until + self.clock_skew)
        return times

    # --- Answers ---

    def _pause(self, response: Optional[httpx.Response], failures: int) -> Op:
        delay = None
        if response is not None:
            delay = retry_after(response.headers.get("Retry-After"), self.now())
        if delay is None:
            delay = backoff(failures, self.random)
        if delay > timedelta(0):
            yield Sleep(delay)

    def _version(self, response: httpx.Response, sent: _Append) -> int:
        body = proto._data(proto._body(response))
        version: Any = body.get("version") if isinstance(body, dict) else None
        if not _is_int(version):
            return sent.seq
        if sent.expected_version is not None and version != sent.seq:
            log.warning(
                "%s: Core answered version %s for an append stamped seq %s",
                sent.entity_id,
                version,
                sent.seq,
            )
        return int(version)

    def append(self, sent: _Append, *, enqueue: bool = False) -> Op:
        """Send one conditional append; return its version, or `None` on a conflict.

        Answers are classified in the design's fixed order. Only refusals that
        Core names as "nothing appended" are resent; every other failure is
        resolved by one read of the item's events.
        """
        request = self._request("POST", "/api/v1/events", content=sent.body)
        sends = 0
        refusals = 0
        resent = False
        while True:
            sends += 1
            response: Optional[httpx.Response]
            try:
                response = yield Send(request)
            except httpx.TransportError:
                response = None
            if response is not None:
                status, code = response.status_code, _error_code(response)
                if 200 <= status < 300:
                    return self._version(response, sent)
                if status == 409 and code == "version_conflict":
                    if resent:
                        raise OutcomeUnknown(sent.item)
                    return None
                if _quota(status, code):
                    raise QuotaExceeded(status, proto._body(response))
                if (status == 503 and code in NAMED_REFUSALS) or status == 429:
                    if sends >= MAX_SENDS:
                        proto.raise_for_status(response)
                    yield from self._pause(response, refusals)
                    refusals += 1
                    continue
                if status == 422 and code == "schema_violation":
                    raise EventRejected(_error_detail(response), proto._body(response))
                if 400 <= status < 500:
                    proto.raise_for_status(response)
            if resent:
                raise OutcomeUnknown(sent.item)
            landed = yield from self._landed(sent, enqueue)
            if landed:
                return sent.seq
            if not enqueue:
                return None
            resent = True

    def _landed(self, sent: _Append, enqueue: bool) -> Op:
        params = {
            "entity_id": sent.entity_id,
            "event_type": sent.event_type,
            "limit": str(OUTCOME_EVENTS),
            "order": "desc",
        }
        try:
            response = yield Send(self._strong_read(params))
        except httpx.TransportError:
            raise OutcomeUnknown(sent.item) from None
        if _quota(response.status_code, _error_code(response)):
            raise QuotaExceeded(response.status_code, proto._body(response))
        if response.status_code != 200:
            raise OutcomeUnknown(sent.item)
        for event in _events(response):
            if event.get("event_type") != sent.event_type:
                continue
            if enqueue:
                return True
            if event.get("version") != sent.seq:
                continue
            if sent.worker is None:
                return True
            payload = event.get("payload")
            if (
                isinstance(payload, dict)
                and payload.get("worker") == sent.worker
                and payload.get("lease_until") == sent.lease_until
            ):
                return True
        return False

    def _newest(self, row: QueueRow) -> Op:
        """The highest-version event among the item's newest few, or `None` when unreadable."""
        params = {"entity_id": row.entity_id, "limit": str(NEWEST_EVENTS), "order": "desc"}
        try:
            response = yield Send(self._strong_read(params))
        except httpx.TransportError:
            return None
        if _quota(response.status_code, _error_code(response)):
            raise QuotaExceeded(response.status_code, proto._body(response))
        if response.status_code != 200:
            return None
        versioned = [e for e in _events(response) if _is_int(e.get("version"))]
        if not versioned:
            return None
        return max(versioned, key=lambda e: int(e["version"]))

    def _recoverable(self, event: Dict[str, Any], *, sweeping: bool, now: datetime) -> bool:
        event_type = event.get("event_type")
        if not isinstance(event_type, str) or not event_type.startswith(self.item_types):
            return False
        state = event_type[len(self.item_types):]
        if state not in STATES or state in TERMINAL:
            return False
        if not sweeping:
            return True
        payload = event.get("payload")
        payload = payload if isinstance(payload, dict) else {}
        if "seq" in payload:
            return False
        if state == "claimed":
            lease_until = parse_ts(payload.get("lease_until"))
            if lease_until is not None and lease_until + self.clock_skew > now:
                return False
        return True

    # --- View ---

    def _view_info(self, response: httpx.Response) -> Optional[ViewInfo]:
        if response.status_code == 404:
            code = _error_code(response)
            if code == "views_disabled":
                raise ViewsDisabled()
            if code == "view_not_found":
                return None
        check_read(response)
        body = proto._body(response)
        return ViewInfo.from_dict(body if isinstance(body, dict) else {})

    def ensure_view(self) -> Op:
        response = yield Send(self._request("GET", self._view_path()))
        info = self._view_info(response)
        if info is None:
            if not self.define_view:
                raise ViewNotDefined(self.view)
            put = self._request("PUT", self._view_path(), content=encode(self.definition))
            check_read((yield Send(put)))
        elif info.definition != self.definition:
            raise QueueDefinitionMismatch(info.generation)
        self.shared.view_ok = True

    def migrate_view(self, expected_generation: Any) -> Op:
        expected = _count("expected_generation", expected_generation, 1)
        response = yield Send(self._request("GET", self._view_path()))
        info = self._view_info(response)
        if info is None:
            raise ViewNotDefined(self.view)
        if info.generation != expected:
            raise QueueDefinitionMismatch(info.generation)
        put = self._request("PUT", self._view_path(), content=encode(self.definition))
        answer = yield Send(put)
        check_read(answer)
        self.shared.view_ok = True
        body = proto._body(answer)
        return ViewInfo.from_dict(body if isinstance(body, dict) else {})

    # --- Queue operations ---

    def enqueue(self, lane: Any, rank: Any, ref: Any, data: Any) -> Op:
        lane = self._lane(self.default_lane if lane is None else lane)
        payload: Dict[str, Any] = {
            "lane": lane,
            "rank": self._rank(rank),
            "seq": 1,
            "expires_at": format_ts(self.now() + self.max_age),
        }
        if ref is not None:
            payload["ref"] = self._ref(ref)
        if data is not None:
            payload["data"] = self._object("data", data)
        self._measure(payload)
        item = self.new_id()
        if not isinstance(item, str) or not ULID.fullmatch(item):
            raise InvalidQueueInput("id", "must be 26 Crockford base32 characters")
        yield EnsureView()
        version = yield from self.append(self._append(item, "enqueued", 0, payload), enqueue=True)
        if version is None:
            raise AlreadyEnqueued(item)
        return QueueEnqueued(id=item, version=version)

    def list(self, lane: Any, after: Any, limit: Any, if_none_match: Optional[str]) -> Op:
        lane = self._lane(lane)
        limit = LIST_LIMIT if limit is None else _count("limit", limit, 1, MAX_PAGE_LIMIT)
        if after is not None and not isinstance(after, str):
            raise InvalidQueueInput("after", "must be a key string from a previous page")
        request = self._page_request(lane, after, limit)
        if if_none_match:
            request = self._request(
                "GET", request.path, request.params, {"If-None-Match": if_none_match}
            )
        response = yield Send(request)
        if response.status_code == 304:
            return NotModified(etag=response.headers.get("ETag"))
        check_read(response)
        return self._page(response)

    def sweep(self, now: Optional[datetime] = None) -> Op:
        now = self.now() if now is None else utc(now)
        expired = 0
        for lane in self.lanes:
            after: Optional[str] = None
            while True:
                response = yield Send(self._page_request(lane, after, SWEEP_PAGE_LIMIT))
                check_read(response)
                page = self._page(response)
                for row in page.rows:
                    if row.expires_at is None or row.expires_at > now:
                        continue
                    if row.status not in WAITING and row.status != "claimed":
                        continue
                    if row.status == "claimed" and not self._lapsed(row, now):
                        continue
                    try:
                        if (yield from self._expire(row, now)):
                            expired += 1
                    except OutcomeUnknown:
                        log.warning("%s: expiry outcome unknown; left for the next sweep", row.entity_id)
                if page.next is None:
                    break
                after = page.next
        return SweepResult(expired=expired)

    def _expire(self, row: QueueRow, now: datetime) -> Op:
        def payload(seq: int) -> Dict[str, Any]:
            return {"lane": row.lane, "rank": row.rank_text, "seq": seq, "reason": "max_age"}

        first = self._append(row.id, "expired", row.seq, payload(row.seq + 1))
        if (yield from self.append(first)) is not None:
            return True
        newest = yield from self._newest(row)
        if newest is None or not self._recoverable(newest, sweeping=True, now=now):
            return False
        version = int(newest["version"])
        retry = self._append(row.id, "expired", version, payload(version + 1))
        return (yield from self.append(retry)) is not None

    def dismiss(self, row: Any, reason: Any) -> Op:
        if not isinstance(row, QueueRow):
            raise InvalidQueueInput("item", "dismiss takes a row returned by list()")
        bound = None
        if _is_int(row.rank) and isinstance(row.key, str):
            raw = {"lane": row.lane, "rank": row.rank_text, "seq": row.seq, "status": row.status}
            bound = self.parse_row({"key": row.key, "state": raw})
        if bound is None or (bound.id, bound.entity_id, bound.lane, bound.rank, bound.seq) != (
            row.id,
            row.entity_id,
            row.lane,
            row.rank,
            row.seq,
        ):
            raise InvalidQueueInput("item", "row failed its binding")

        def payload(seq: int) -> Dict[str, Any]:
            body: Dict[str, Any] = {"lane": row.lane, "rank": row.rank_text, "seq": seq}
            if reason is not None:
                body["reason"] = self._reason(reason)
            return body

        self._measure(payload(row.seq + 1))
        first = self._append(row.id, "dismissed", row.seq, payload(row.seq + 1))
        if (yield from self.append(first)) is not None:
            return None
        newest = yield from self._newest(row)
        if newest is None or not self._recoverable(newest, sweeping=False, now=self.now()):
            raise ItemNotOpen(row.id)
        version = int(newest["version"])
        retry = self._append(row.id, "dismissed", version, payload(version + 1))
        if (yield from self.append(retry)) is None:
            raise ItemNotOpen(row.id)
        return None

    # --- work() ---

    def work(self, worker: Any) -> Op:
        if not isinstance(worker, str) or not WORKER.fullmatch(worker):
            raise InvalidQueueInput("worker", "must match ^[A-Za-z0-9_.-]{1,64}$")
        yield EnsureView()
        last_sweep = self.now()
        while True:
            job, revision, due = yield from self._scan(worker)
            if job is not None:
                yield Deliver(job)
                continue
            now = self.now()
            if now - last_sweep >= self.lease:
                last_sweep = now
                try:
                    yield from self.sweep(now)
                except QuotaExceeded:
                    raise
                except (httpx.TransportError, AllSourceError) as err:
                    log.warning("queue %s: sweep failed: %s", self.name, err)
            yield from self._wait(revision, due)

    def _read_in_work(self, request: QueueRequest) -> Op:
        failures = 0
        while True:
            try:
                response = yield Send(request)
            except httpx.TransportError:
                yield from self._pause(None, failures)
                failures += 1
                continue
            status, code = response.status_code, _error_code(response)
            if 200 <= status < 300:
                return response
            if _quota(status, code):
                raise QuotaExceeded(status, proto._body(response))
            if status in (429, 503):
                yield from self._pause(response, failures)
            elif 400 <= status < 500:
                proto.raise_for_status(response)
            else:
                yield from self._pause(None, failures)
            failures += 1

    def _scan(self, worker: str) -> Op:
        now = self.now()
        revisions: List[int] = []
        due: Optional[datetime] = None
        for lane in self.lanes:
            after: Optional[str] = None
            pages = 0
            while True:
                response = yield from self._read_in_work(self._page_request(lane, after, self.page_limit))
                page = self._page(response)
                pages += 1
                revisions.append(page.revision)
                candidates: List[QueueRow] = []
                for row in page.rows:
                    if row.expires_at is not None and row.expires_at <= now:
                        continue
                    if self.claimable(row, now):
                        candidates.append(row)
                        continue
                    for moment in self._times(row):
                        if moment > now and (due is None or moment < due):
                            due = moment
                if candidates:
                    offset = self.start_offset(len(candidates))
                    if not _is_int(offset) or not 0 <= offset < len(candidates):
                        offset = 0
                    candidates = candidates[offset:] + candidates[:offset]
                for row in candidates:
                    job = yield from self._claim(row, worker, now)
                    if job is not None:
                        return job, None, None
                if page.next is not None and pages < self.max_pages_per_scan:
                    after = page.next
                    continue
                break
        return None, (min(revisions) if revisions else 0), due

    def _claim(self, row: QueueRow, worker: str, now: datetime) -> Op:
        if row.attempts >= self.max_attempts:
            payload = {"lane": row.lane, "rank": row.rank_text, "seq": row.seq + 1, "reason": "max_attempts"}
            try:
                yield from self.append(self._append(row.id, "dead_lettered", row.seq, payload))
            except OutcomeUnknown:
                log.warning("%s: dead-letter outcome unknown", row.entity_id)
            return None
        lease_until = now + self.lease
        stamp = format_ts(lease_until)
        attempt = row.attempts + 1
        payload = {
            "lane": row.lane,
            "rank": row.rank_text,
            "seq": row.seq + 1,
            "worker": worker,
            "lease_until": stamp,
            "attempt": attempt,
        }
        sent = self._append(row.id, "claimed", row.seq, payload, worker=worker, lease_until=stamp)
        try:
            version = yield from self.append(sent)
        except OutcomeUnknown:
            log.warning("%s: claim outcome unknown; left for its lease", row.entity_id)
            return None
        if version is None:
            return None
        return JobState(
            id=row.id,
            entity_id=row.entity_id,
            lane=row.lane,
            rank_text=row.rank_text,
            version=version,
            attempt=attempt,
            worker=worker,
            lease_until=parse_ts(stamp) or lease_until,
            last_write=now,
            row=row,
        )

    def _wait(self, revision: int, due: Optional[datetime]) -> Op:
        """Long-poll `changes` until the scan should run again."""
        failures = 0
        while True:
            now = self.now()
            if due is not None and due <= now:
                return
            wait = MAX_WAIT_SECONDS
            if due is not None:
                wait = min(MAX_WAIT_SECONDS, max(1, math.ceil((due - now).total_seconds())))
            request = self._request(
                "GET",
                f"{self._view_path()}/changes",
                {"after": str(revision), "wait": str(wait), "limit": str(CHANGES_LIMIT)},
                timeout=wait + WAIT_GRACE_SECONDS,
            )
            try:
                response = yield Send(request, shared=True)
            except httpx.TransportError:
                yield from self._pause(None, failures)
                failures += 1
                continue
            status, code = response.status_code, _error_code(response)
            if status == 200:
                body = proto._body(response)
                body = body if isinstance(body, dict) else {}
                if body.get("changes") or body.get("revision") != revision:
                    return
                failures = 0
                continue
            if status == 409 and code == "view_reset":
                return
            if _quota(status, code):
                raise QuotaExceeded(status, proto._body(response))
            if status in (429, 503):
                yield from self._pause(response, failures)
            elif 400 <= status < 500:
                proto.raise_for_status(response)
            else:
                yield from self._pause(None, failures)
            failures += 1

    # --- Jobs ---

    @staticmethod
    def _held(job: JobState) -> None:
        if job.lost or not job.held:
            raise LeaseLost(job.id)

    def _job_payload(self, job: JobState) -> Dict[str, Any]:
        return {"lane": job.lane, "rank": job.rank_text, "seq": job.version + 1}

    def _job_write(self, job: JobState, state: str, payload: Dict[str, Any], **match: Any) -> Op:
        sent = self._append(job.id, state, job.version, payload, **match)
        version = yield from self.append(sent)
        if version is None:
            job.lost = True
            job.held = False
            job.pending = UNSET
            raise LeaseLost(job.id)
        job.version = version
        return version

    def _settle(self, job: JobState, state: str, payload: Dict[str, Any]) -> Op:
        self._measure(payload)
        self._held(job)
        job.pending = UNSET
        yield from self._job_write(job, state, payload)
        job.held = False

    def complete(self, job: JobState, ref: Any, data: Any) -> Op:
        payload = self._job_payload(job)
        if ref is not None:
            payload["ref"] = self._ref(ref)
        if data is not None:
            payload["data"] = self._object("data", data)
        yield from self._settle(job, "completed", payload)

    def fail(self, job: JobState, reason: Any, retry: bool) -> Op:
        reason = self._reason(reason)
        payload = self._job_payload(job)
        if retry and job.attempt < self.max_attempts:
            delay = min(self.retry_backoff * (2 ** (job.attempt - 1)), self.lease)
            payload["not_before"] = format_ts(self.now() + delay)
            payload["reason"] = reason
            yield from self._settle(job, "retry_scheduled", payload)
        else:
            payload["reason"] = reason
            yield from self._settle(job, "dead_lettered", payload)

    def release(self, job: JobState) -> Op:
        yield from self._settle(job, "released", self._job_payload(job))

    def extend_due(self, job: JobState) -> Optional[datetime]:
        if job.lost or not job.held or job.extend_error is not None:
            return None
        due = job.last_write + self.lease / 2
        if job.extend_retry is not None and job.extend_retry > due:
            return job.extend_retry
        return due

    def extend_failed(self, job: JobState, error: Exception) -> None:
        """Auto-extend stops on a spent quota; any other failure waits a full `lease / 2`."""
        if isinstance(error, QuotaExceeded):
            job.extend_error = error
        else:
            job.extend_retry = self.now() + self.lease / 2

    def extend(self, job: JobState, lease: Any = None) -> Op:
        duration = self.lease if lease is None else _timedelta("lease", lease, positive=True)
        self._held(job)
        now = self.now()
        if now - job.last_write < self.lease / 2:
            return
        lease_until = now + duration
        stamp = format_ts(lease_until)
        payload = self._job_payload(job)
        payload.update({"worker": job.worker, "lease_until": stamp, "attempt": job.attempt})
        yield from self._job_write(job, "claimed", payload, worker=job.worker, lease_until=stamp)
        job.last_write = now
        job.lease_until = parse_ts(stamp) or lease_until

    def job_data(self, job: JobState) -> Op:
        if job.data is not UNSET:
            return job.data
        params = {"entity_id": job.entity_id, "event_type": f"{self.item_types}enqueued", "limit": "1"}
        response = yield Send(self._request("GET", "/api/v1/events/query", params))
        check_read(response)
        value = None
        for event in _events(response):
            payload = event.get("payload")
            if isinstance(payload, dict):
                value = payload.get("data")
            break
        job.data = value
        return value

    # --- Progress ---

    def _progress_body(self, job: JobState, data: Dict[str, Any]) -> bytes:
        payload = {"item": job.id, "seq_at_report": job.version, "data": data}
        self._measure(payload)
        return encode(
            {
                "event_type": f"queue.{self.name}.progress.reported",
                "entity_id": f"queue:{self.name}:progress",
                "payload": payload,
            }
        )

    def progress_offer(self, job: JobState, data: Any) -> Optional[bytes]:
        """The body to send now, or `None` when the value is held for the window's end."""
        value = self._object("data", data)
        body = self._progress_body(job, value)
        if job.lost or not job.held:
            return None
        now = self.now()
        if job.progress_at is None or now - job.progress_at >= PROGRESS_WINDOW:
            job.progress_at = now
            job.pending = UNSET
            return body
        job.pending = value
        return None

    def progress_due(self, job: JobState) -> Optional[datetime]:
        if job.lost or not job.held or job.pending is UNSET or job.progress_at is None:
            return None
        return job.progress_at + PROGRESS_WINDOW

    def progress_flush(self, job: JobState) -> Optional[bytes]:
        due = self.progress_due(job)
        if due is None:
            return None
        now = self.now()
        if now < due:
            return None
        body = self._progress_body(job, job.pending)
        job.progress_at = now
        job.pending = UNSET
        return body

    def send_progress(self, body: bytes) -> Op:
        """Unconditional and best effort: no answer, or any non-2xx, is dropped."""
        request = self._request("POST", "/api/v1/events", content=body)
        try:
            response = yield Send(request)
        except httpx.HTTPError as err:
            log.debug("queue %s: progress dropped: %s", self.name, err)
            return
        if not 200 <= response.status_code < 300:
            log.debug("queue %s: progress dropped: HTTP %s", self.name, response.status_code)


def validate_name(name: Any) -> str:
    if not isinstance(name, str) or not NAME.fullmatch(name):
        raise InvalidQueueInput("name", "must match ^[a-z][a-z0-9_]{0,41}$")
    return name


def core_options(options: Mapping[str, Any]) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Split keyword options into the core's and the driver's (`sleep`)."""
    driver = {"sleep": options.get("sleep")}
    known = {
        "lanes": None,
        "lease": timedelta(minutes=5),
        "max_age": timedelta(days=14),
        "max_attempts": 5,
        "retry_backoff": timedelta(seconds=30),
        "clock_skew": timedelta(seconds=5),
        "define_view": True,
        "page_limit": 20,
        "max_pages_per_scan": 5,
        "clock": None,
        "new_id": None,
        "start_offset": None,
        "random": None,
    }
    unknown = set(options) - set(known) - {"sleep"}
    if unknown:
        raise InvalidQueueInput(sorted(unknown)[0], "is not a queue option")
    core = {key: options.get(key, default) for key, default in known.items()}
    return core, driver

"""Type definitions for AllSource SDK."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Dict, List, Mapping, Optional, Union


class AllSourceError(Exception):
    """Error returned by the AllSource API."""

    def __init__(
        self,
        code: str,
        message: str,
        status_code: int = 0,
        body: Optional[Any] = None,
    ) -> None:
        super().__init__(message)
        self.code = code
        self.status_code = status_code
        self.body = body

    @property
    def reason(self) -> Optional[str]:
        """The gateway's refusal reason (e.g. `legacy_key_sunset`), when the body carries one."""
        return body_reason(self.body)

    def is_unauthorized(self) -> bool:
        return self.status_code == 401

    def is_bad_request(self) -> bool:
        return self.status_code == 400

    def is_not_found(self) -> bool:
        return self.status_code == 404

    def is_rate_limited(self) -> bool:
        """A `429`, or a `503` whose body names a refusal `scope`."""
        return is_rate_limit_refusal(self.status_code, refusal_scope(self.body))

    def is_server_error(self) -> bool:
        """A 5xx that is not a capacity refusal."""
        return self.status_code >= 500 and not self.is_rate_limited()

    def is_circuit_open(self) -> bool:
        return False

    def is_retryable(self) -> bool:
        """A transient status that may succeed when resent."""
        return self.status_code in RETRYABLE_STATUSES and not self.is_rate_limited()

    def is_core_restarting(self) -> bool:
        """`503 not_ready` or `503 core_unavailable`: no handler ran, so any method may be resent.

        A refused connection means the same; it surfaces as `httpx.ConnectError`,
        which `allsource_client.is_core_restarting` also recognises.
        """
        return self.status_code == 503 and error_code(self.body) in RESTART_CODES

    def is_egress_ledger_unavailable(self) -> bool:
        """`503 egress_budget_unavailable` with reason `ledger_unavailable`.

        A gateway can report this after Core ran the request, so only reads resend it.
        """
        return (
            self.status_code == 503
            and error_code(self.body) == "egress_budget_unavailable"
            and isinstance(self.body, dict)
            and self.body.get("reason") == "ledger_unavailable"
        )


RETRYABLE_STATUSES = (408, 500, 502, 503, 504)
RESTART_CODES = ("not_ready", "core_unavailable")


def error_code(body: Any) -> Optional[str]:
    """`{"error": "<code>"}` from Core and the control plane, `{"error": {"code": ...}}` from the Query Service."""
    if not isinstance(body, dict):
        return None
    error = body.get("error")
    if isinstance(error, str):
        return error
    if isinstance(error, dict) and isinstance(error.get("code"), str):
        return str(error["code"])
    return None


def refusal_scope(body: Any) -> Optional[str]:
    """The refusal `scope` from a rate-limit body, top level or under `error`."""
    if not isinstance(body, dict):
        return None
    scope = body.get("scope")
    if scope is None and isinstance(body.get("error"), dict):
        scope = body["error"].get("scope")
    return scope if isinstance(scope, str) else None


def is_rate_limit_refusal(status: int, scope: Optional[str]) -> bool:
    """A 429 always; a 503 only when the body names a refusal `scope`."""
    return status == 429 or (status == 503 and scope is not None)


class ProtocolError(AllSourceError):
    """The server answered well-formed but broke the API contract, so the client cannot progress."""

    def __init__(self, message: str) -> None:
        super().__init__("protocol", message)


class CircuitOpenError(AllSourceError):
    """The circuit breaker is open: calls fail fast for `retry_after_secs`."""

    def __init__(self, retry_after_secs: int) -> None:
        super().__init__(
            "circuit_open",
            f"circuit breaker open: backend unavailable, retry after {retry_after_secs}s",
        )
        self.retry_after_secs = retry_after_secs

    def is_circuit_open(self) -> bool:
        return True


def body_reason(body: Any) -> Optional[str]:
    """`reason` at the top level (gateway) or under `error` (Query Service)."""
    if not isinstance(body, dict):
        return None
    for source in (body, body.get("error")):
        if isinstance(source, dict):
            reason = source.get("reason")
            if isinstance(reason, str) and reason:
                return reason
    return None


LEGACY_KEY_SUNSET = "legacy_key_sunset"


class LegacyKeySunsetError(AllSourceError):
    """`401 legacy_key_sunset`: a managed key minted before registered client keys.

    The gateway stopped accepting it at `ALLSOURCE_LEGACY_KEY_SUNSET`. Switch to
    a registered ES256 client key (`Es256AssertionProvider`) or a dashboard key.
    """


class VersionConflictError(AllSourceError):
    """`409 version_conflict`: a read-model commit raced another writer."""

    def __init__(
        self,
        message: str,
        status_code: int,
        expected_version: int,
        current_version: int,
        body: Optional[Any] = None,
    ) -> None:
        super().__init__("version_conflict", message, status_code, body)
        self.expected_version = expected_version
        self.current_version = current_version


class EpochChangedError(VersionConflictError):
    """The event-feed generation changed.

    Rebuild from position 0 of `current_version` and commit with `reset=True`.
    """


class ViewResetError(AllSourceError):
    """`409 view_reset`: the `after` revision predates the view's last reset."""

    def __init__(
        self,
        message: str,
        status_code: int,
        generation: int,
        body: Optional[Any] = None,
    ) -> None:
        super().__init__("view_reset", message, status_code, body)
        self.generation = generation


class InvalidViewError(AllSourceError):
    """`400 invalid_view`: Core rejected a view definition."""

    def __init__(
        self,
        message: str,
        status_code: int,
        detail: str,
        body: Optional[Any] = None,
    ) -> None:
        super().__init__("invalid_view", message, status_code, body)
        self.detail = detail


class RateLimitedError(AllSourceError):
    """`429` or `503`; `retry_after` is in seconds when the server sent one.

    `scope` is the refusal scope (`tenant`, `global_fair_share`, `global`) when
    the body names one. A `503` without a scope is a server error that was
    already retried; `is_rate_limited()` tells the two apart.
    """

    def __init__(
        self,
        code: str,
        message: str,
        status_code: int,
        retry_after: Optional[float],
        body: Optional[Any] = None,
        scope: Optional[str] = None,
    ) -> None:
        super().__init__(code, message, status_code, body)
        self.retry_after = retry_after
        self.scope = scope if scope is not None else refusal_scope(body)


class QueueError(AllSourceError):
    """Base of the errors a work queue raises itself."""


class InvalidQueueInput(QueueError):
    """An input broke a queue rule; nothing was sent."""

    def __init__(self, field: str, message: str) -> None:
        super().__init__("invalid_queue_input", f"{field}: {message}")
        self.field = field


class PayloadTooLarge(QueueError):
    """The event payload is over the queue's byte limit; nothing was sent."""

    def __init__(self, size: int, limit: int) -> None:
        super().__init__(
            "payload_too_large",
            f"queue payload is {size} bytes, over the {limit}-byte limit; "
            "store the document elsewhere and pass its id as ref",
        )
        self.bytes = size
        self.limit = limit


class AlreadyEnqueued(QueueError):
    """`enqueue` got `409`: the item's entity already had events."""

    def __init__(self, id: str) -> None:
        super().__init__("already_enqueued", f"item {id} already exists", 409)
        self.id = id


class QueueDefinitionMismatch(QueueError):
    """The stored queue view differs from this SDK's, or moved under `migrate_view`."""

    def __init__(self, stored_generation: int) -> None:
        super().__init__(
            "queue_definition_mismatch",
            f"the stored queue view (generation {stored_generation}) is not this SDK's; "
            "call migrate_view(expected_generation) to replace it",
        )
        self.stored_generation = stored_generation


class ViewsDisabled(QueueError):
    """View info answered `404 views_disabled`: Core runs without `ALLSOURCE_VIEWS`."""

    def __init__(self) -> None:
        super().__init__("views_disabled", "views are disabled on this Core", 404)


class ViewNotDefined(QueueError):
    """The queue view does not exist and `define_view` is off."""

    def __init__(self, view: str) -> None:
        super().__init__("view_not_found", f"view {view} is not defined and define_view is off", 404)
        self.view = view


class LeaseLost(QueueError):
    """A job write found the item no longer held by this job."""

    def __init__(self, id: str) -> None:
        super().__init__("lease_lost", f"item {id} is no longer held by this job", 409)
        self.id = id


class ItemNotOpen(QueueError):
    """`dismiss` found the item closed, or still conflicting after its one recovery retry."""

    def __init__(self, id: str) -> None:
        super().__init__("item_not_open", f"item {id} is not open", 409)
        self.id = id


class OutcomeUnknown(QueueError):
    """An append may or may not have landed, and reading it back did not settle it."""

    def __init__(self, id: str) -> None:
        super().__init__("outcome_unknown", f"the outcome of the append to item {id} is unknown")
        self.id = id


class QuotaExceeded(QueueError):
    """`402`, or `429 quota_exceeded`: the tenant's quota is spent; nothing is resent."""

    def __init__(self, status: int, body: Optional[Any] = None) -> None:
        super().__init__("quota_exceeded", "the tenant's quota is spent", status, body)
        self.status = status


class EventRejected(QueueError):
    """`422 schema_violation`: Core refused the event against the tenant's schema."""

    def __init__(self, detail: str, body: Optional[Any] = None) -> None:
        super().__init__("schema_violation", detail, 422, body)
        self.detail = detail


@dataclass(frozen=True)
class ResponseMeta:
    """Response headers a caller needs to poll politely.

    `etag`, `rate_limit` (`RateLimit`) and `rate_limit_policy` (`RateLimit-Policy`)
    are verbatim. `body_bytes` is the decoded body length, `None` on a 304.
    """

    etag: Optional[str] = None
    rate_limit: Optional[str] = None
    rate_limit_policy: Optional[str] = None
    body_bytes: Optional[int] = None

    @classmethod
    def from_headers(cls, headers: Mapping[str, str], body_bytes: Optional[int] = None) -> ResponseMeta:
        return cls(
            etag=headers.get("etag"),
            rate_limit=headers.get("ratelimit"),
            rate_limit_policy=headers.get("ratelimit-policy"),
            body_bytes=body_bytes,
        )


@dataclass(frozen=True)
class NotModified:
    """`304 Not Modified`: the state behind `etag` is unchanged.

    `meta` carries the 304's own headers where the call reports them.
    """

    etag: Optional[str]
    meta: Optional[ResponseMeta] = field(default=None, compare=False)


@dataclass
class Event:
    """An event in the AllSource event store."""

    id: str
    entity_id: str
    event_type: str
    payload: Dict[str, Any]
    timestamp: str
    version: int
    tenant_id: Optional[str] = None
    metadata: Optional[Any] = None
    valid_from: Optional[str] = None
    valid_to: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> Event:
        return cls(
            id=data["id"],
            entity_id=data["entity_id"],
            event_type=data["event_type"],
            payload=data.get("payload", {}),
            timestamp=data["timestamp"],
            version=data.get("version", 0),
            tenant_id=data.get("tenant_id"),
            metadata=data.get("metadata"),
            valid_from=data.get("valid_from"),
            valid_to=data.get("valid_to"),
        )


@dataclass
class EventList:
    """A page of events from `GET /api/v1/events/query`."""

    events: List[Event]
    count: int
    total_count: Optional[int] = None
    has_more: bool = False
    entity_version: Optional[int] = None
    etag: Optional[str] = None
    meta: Optional[ResponseMeta] = field(default=None, compare=False)
    has_more_reported: bool = field(default=False, compare=False)
    """False when an older Core sent no `has_more`, so `has_more` is a guess."""

    @classmethod
    def from_dict(
        cls,
        data: Dict[str, Any],
        etag: Optional[str] = None,
        meta: Optional[ResponseMeta] = None,
    ) -> EventList:
        events_data = data.get("events", data.get("data", []))
        return cls(
            events=[Event.from_dict(e) for e in events_data],
            count=data.get("count", len(events_data)),
            total_count=data.get("total_count"),
            has_more=bool(data.get("has_more", False)),
            entity_version=data.get("entity_version"),
            etag=etag,
            meta=meta,
            has_more_reported=isinstance(data.get("has_more"), bool),
        )


@dataclass
class EntityState:
    """Folded state of one entity, `GET /api/v1/entities/{id}/state`."""

    entity_id: str
    current_state: Dict[str, Any]
    event_count: int
    last_updated: Optional[str]
    as_of: Optional[str]
    version: int
    etag: Optional[str] = None
    history: Optional[List[Dict[str, Any]]] = None
    as_of_valid: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Dict[str, Any], etag: Optional[str] = None) -> EntityState:
        event_count = data.get("event_count", 0)
        return cls(
            entity_id=data.get("entity_id", ""),
            current_state=data.get("current_state") or {},
            event_count=event_count,
            last_updated=data.get("last_updated"),
            as_of=data.get("as_of"),
            version=data.get("version", event_count),
            etag=etag,
            history=data.get("history"),
            as_of_valid=data.get("as_of_valid"),
        )


@dataclass(frozen=True)
class FeedCursor:
    """A position in the tenant's event feed."""

    epoch: int
    position: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> FeedCursor:
        return cls(epoch=data["epoch"], position=data["position"])

    def to_dict(self) -> Dict[str, int]:
        return {"epoch": self.epoch, "position": self.position}


@dataclass
class FeedPage:
    """One page of `GET /api/v1/event-feed`."""

    tenant_id: str
    cursor: FeedCursor
    head: FeedCursor
    events: List[Event]
    positions: List[int]
    caught_up: bool

    @property
    def next_cursor(self) -> FeedCursor:
        """Cursor to resume from: the last element of `positions`."""
        if not self.positions:
            return self.cursor
        return FeedCursor(epoch=self.cursor.epoch, position=self.positions[-1])

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> FeedPage:
        return cls(
            tenant_id=data.get("tenant_id", ""),
            cursor=FeedCursor.from_dict(data["cursor"]),
            head=FeedCursor.from_dict(data["head"]),
            events=[Event.from_dict(e) for e in data.get("events", [])],
            positions=list(data.get("positions", [])),
            caught_up=bool(data.get("caught_up", False)),
        )


@dataclass
class ReadModelPage:
    """One page of `GET /api/v1/read-models/{name}`.

    With `unchanged` true, `rows` is empty and says nothing about deletions.
    """

    revision: int
    content_revision: int
    checkpoint: Optional[FeedCursor]
    ready: bool
    unchanged: bool
    rows: Dict[str, Any]
    next: Optional[str]

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ReadModelPage:
        checkpoint = data.get("checkpoint")
        return cls(
            revision=data.get("revision", 0),
            content_revision=data.get("content_revision", 0),
            checkpoint=FeedCursor.from_dict(checkpoint) if checkpoint else None,
            ready=bool(data.get("ready", False)),
            unchanged=bool(data.get("unchanged", False)),
            rows=data.get("rows") or {},
            next=data.get("next"),
        )


@dataclass
class ReadModelCommit:
    """Body of `PUT /api/v1/read-models/{name}`. A `None` change deletes the row."""

    expected_revision: int
    checkpoint: FeedCursor
    changes: Dict[str, Optional[Any]]
    ready: bool = True
    reset: bool = False

    def to_dict(self) -> Dict[str, Any]:
        return {
            "expected_revision": self.expected_revision,
            "checkpoint": self.checkpoint.to_dict(),
            "ready": self.ready,
            "reset": self.reset,
            "changes": dict(self.changes),
        }


@dataclass
class ViewInfo:
    """A view definition and its fold progress."""

    view: str
    definition: Dict[str, Any]
    generation: int
    revision: int
    checkpoint: Optional[FeedCursor]
    ready: bool

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ViewInfo:
        checkpoint = data.get("checkpoint")
        return cls(
            view=data.get("view", ""),
            definition=data.get("definition") or {},
            generation=data.get("generation", 0),
            revision=data.get("revision", 0),
            checkpoint=FeedCursor.from_dict(checkpoint) if checkpoint else None,
            ready=bool(data.get("ready", False)),
        )


@dataclass
class ViewSummary:
    """One entry of `GET /api/v1/views`."""

    view: str
    generation: int
    revision: int
    ready: bool

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ViewSummary:
        return cls(
            view=data.get("view", ""),
            generation=data.get("generation", 0),
            revision=data.get("revision", 0),
            ready=bool(data.get("ready", False)),
        )


@dataclass
class ViewRow:
    """One row of a view. `state` is `None` for a deletion in a changes page."""

    key: str
    state: Optional[Dict[str, Any]]
    version: int

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ViewRow:
        return cls(
            key=data["key"],
            state=data.get("state"),
            version=data.get("version", 0),
        )


@dataclass
class ViewLatest:
    """Latest state of one view row."""

    view: str
    key: str
    state: Dict[str, Any]
    version: int
    revision: int
    generation: int
    ready: bool
    etag: Optional[str] = None

    @classmethod
    def from_dict(cls, data: Dict[str, Any], etag: Optional[str] = None) -> ViewLatest:
        return cls(
            view=data.get("view", ""),
            key=data.get("key", ""),
            state=data.get("state") or {},
            version=data.get("version", 0),
            revision=data.get("revision", 0),
            generation=data.get("generation", 0),
            ready=bool(data.get("ready", False)),
            etag=etag,
        )


@dataclass(frozen=True)
class ViewNotFound:
    """No row for `key`. `ready` false means the view may still be rebuilding."""

    view: str
    key: str
    ready: bool


@dataclass
class ViewEntitiesPage:
    """One page of `GET /api/v1/views/{view}/entities`."""

    view: str
    rows: List[ViewRow]
    next: Optional[str]
    revision: int
    content_revision: int
    generation: int
    ready: bool

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ViewEntitiesPage:
        return cls(
            view=data.get("view", ""),
            rows=[ViewRow.from_dict(r) for r in data.get("rows", [])],
            next=data.get("next"),
            revision=data.get("revision", 0),
            content_revision=data.get("content_revision", 0),
            generation=data.get("generation", 0),
            ready=bool(data.get("ready", False)),
        )


@dataclass
class ViewChanges:
    """One page of `GET /api/v1/views/{view}/changes`."""

    view: str
    changes: List[ViewRow]
    revision: int
    caught_up: bool
    generation: int

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> ViewChanges:
        return cls(
            view=data.get("view", ""),
            changes=[ViewRow.from_dict(r) for r in data.get("changes", [])],
            revision=data.get("revision", 0),
            caught_up=bool(data.get("caught_up", False)),
            generation=data.get("generation", 0),
        )


@dataclass(frozen=True)
class SyncUpsert:
    """A row to create or replace in the caller's copy of the view."""

    key: str
    state: Dict[str, Any]
    version: int


@dataclass(frozen=True)
class SyncDelete:
    """A row to remove from the caller's copy of the view."""

    key: str
    version: int


@dataclass(frozen=True)
class SyncReset:
    """The view was reset; drop every stored row before the snapshot that follows."""

    generation: int


@dataclass(frozen=True)
class SyncCheckpoint:
    """Store `revision` with the rows yielded so far; pass it back as `checkpoint`."""

    revision: int
    generation: int


SyncItem = Union[SyncUpsert, SyncDelete, SyncReset, SyncCheckpoint]


@dataclass
class PrimeProjection:
    """A Prime entity-type projection definition."""

    entity_type: str
    field_policies: Dict[str, str]

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> PrimeProjection:
        return cls(
            entity_type=data.get("entity_type", ""),
            field_policies=data.get("field_policies", {}),
        )


@dataclass
class PrimeProjectionAck:
    """Acknowledgement of a defined Prime projection."""

    entity_type: str
    persisted: bool

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> PrimeProjectionAck:
        return cls(
            entity_type=data.get("entity_type", ""),
            persisted=data.get("persisted", False),
        )


@dataclass
class PrimeSnapshot:
    """A projected snapshot of a Prime node."""

    entity_type: str
    fields: Dict[str, Any]
    observation_count: int

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> PrimeSnapshot:
        return cls(
            entity_type=data.get("entity_type", ""),
            fields=data.get("fields", {}),
            observation_count=data.get("observation_count", 0),
        )


@dataclass
class PrimeProvenance:
    """Provenance for a single projected field of a Prime node."""

    field: str
    value: Any
    source_event_id: str
    source_event_at: str
    merge_policy_applied: str

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> PrimeProvenance:
        return cls(
            field=data.get("field", ""),
            value=data.get("value"),
            source_event_id=data.get("source_event_id", ""),
            source_event_at=data.get("source_event_at", ""),
            merge_policy_applied=data.get("merge_policy_applied", ""),
        )

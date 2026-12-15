"""Response types for entity listing, projections, replays, consumers and streams."""

from __future__ import annotations

import secrets
from dataclasses import dataclass, field
from typing import Any, Dict, List, Mapping, Optional

from allsource_client.types import Event


_HEX = frozenset("0123456789abcdef")


class ReadId:
    """Identifies one read walk, sent as `X-Allsource-Read-Id`.

    Every page of an `EventPaginator` carries the same id, so the server can
    count a walk's pages together. The id is 16 lowercase hex characters, the
    pattern Core and the gateway accept.
    """

    __slots__ = ("_value",)

    def __init__(self, value: Optional[str] = None) -> None:
        if value is None:
            value = secrets.token_hex(8)
        elif ReadId.parse(value) is None:
            raise ValueError(f"a read id is 16 lowercase hex characters, got {value!r}")
        self._value = value

    @staticmethod
    def parse(text: str) -> Optional[ReadId]:
        """The id in `text`, or `None` unless it is exactly 16 lowercase hex characters."""
        if len(text) != 16 or not set(text) <= _HEX:
            return None
        read_id = ReadId.__new__(ReadId)
        read_id._value = text
        return read_id

    def __str__(self) -> str:
        return self._value

    def __repr__(self) -> str:
        return f"ReadId({self._value!r})"

    def __eq__(self, other: object) -> bool:
        return isinstance(other, ReadId) and other._value == self._value

    def __hash__(self) -> int:
        return hash(self._value)


def _int(value: Any) -> int:
    return value if isinstance(value, int) and not isinstance(value, bool) else 0


def _float(value: Any) -> float:
    return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else 0.0


def _opt_str(value: Any) -> Optional[str]:
    return value if isinstance(value, str) else None


@dataclass
class EntitySummary:
    """One entity from `GET /api/v1/entities`."""

    entity_id: str
    event_count: int
    last_event_type: str
    last_event_at: str

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> EntitySummary:
        return cls(
            entity_id=str(data.get("entity_id", "")),
            event_count=_int(data.get("event_count")),
            last_event_type=str(data.get("last_event_type", "")),
            last_event_at=str(data.get("last_event_at", "")),
        )


@dataclass
class ListEntitiesResponse:
    """Entities sorted by last-event time, ties broken by `entity_id`.

    `total` counts the matches before `limit` and `offset`.
    """

    entities: List[EntitySummary]
    total: int
    has_more: bool

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ListEntitiesResponse:
        return cls(
            entities=[EntitySummary.from_dict(e) for e in data.get("entities") or []],
            total=_int(data.get("total")),
            has_more=bool(data.get("has_more", False)),
        )


@dataclass
class DuplicateGroup:
    """Entities sharing the same values of the `group_by` payload fields."""

    key: Any
    entity_ids: List[str]
    count: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DuplicateGroup:
        return cls(
            key=data.get("key"),
            entity_ids=[str(e) for e in data.get("entity_ids") or []],
            count=_int(data.get("count")),
        )


@dataclass
class DetectDuplicatesResponse:
    """Groups with more than one entity, from `GET /api/v1/entities/duplicates`."""

    duplicates: List[DuplicateGroup]
    total: int
    has_more: bool

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DetectDuplicatesResponse:
        return cls(
            duplicates=[DuplicateGroup.from_dict(g) for g in data.get("duplicates") or []],
            total=_int(data.get("total")),
            has_more=bool(data.get("has_more", False)),
        )


@dataclass
class Projection:
    """A projection; fields other than `name` and `state` land in `extra`."""

    name: str
    state: Any = None
    extra: Dict[str, Any] = field(default_factory=dict)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Projection:
        return cls(
            name=str(data.get("name", "")),
            state=data.get("state"),
            extra={k: v for k, v in data.items() if k not in ("name", "state")},
        )


@dataclass
class ProjectionsResponse:
    """`GET /api/v1/projections`."""

    projections: List[Projection]
    total: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionsResponse:
        return cls(
            projections=[Projection.from_dict(p) for p in data.get("projections") or []],
            total=_int(data.get("total")),
        )


@dataclass
class ProjectionReplayEventType:
    event_type: str
    count: int
    share: float

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionReplayEventType:
        return cls(
            event_type=str(data.get("event_type", "")),
            count=_int(data.get("count")),
            share=_float(data.get("share")),
        )


@dataclass
class ProjectionReplayEntity:
    entity_id: str
    event_count: int

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionReplayEntity:
        return cls(entity_id=str(data.get("entity_id", "")), event_count=_int(data.get("event_count")))


@dataclass
class ProjectionReplayCheck:
    """A replay safety invariant the server asserts."""

    key: str
    label: str
    status: str
    detail: str

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionReplayCheck:
        return cls(
            key=str(data.get("key", "")),
            label=str(data.get("label", "")),
            status=str(data.get("status", "")),
            detail=str(data.get("detail", "")),
        )


@dataclass
class ProjectionReplayAnalysis:
    """Read-only impact analysis of replaying one tenant projection."""

    projection_name: str
    projection_title: str
    projection_kind: str
    projection_status: str
    current_entity_count: int
    total_events: int
    sampled_events: int
    analysis_scope: str
    event_type_distribution: List[ProjectionReplayEventType]
    sampled_entity_count: int
    sampled_entities: List[ProjectionReplayEntity]
    first_event_at: Optional[str]
    last_event_at: Optional[str]
    analyzed_at: str
    ready_to_replay: bool
    checks: List[ProjectionReplayCheck]
    warnings: List[str]

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionReplayAnalysis:
        return cls(
            projection_name=str(data.get("projection_name", "")),
            projection_title=str(data.get("projection_title", "")),
            projection_kind=str(data.get("projection_kind", "")),
            projection_status=str(data.get("projection_status", "")),
            current_entity_count=_int(data.get("current_entity_count")),
            total_events=_int(data.get("total_events")),
            sampled_events=_int(data.get("sampled_events")),
            analysis_scope=str(data.get("analysis_scope", "")),
            event_type_distribution=[
                ProjectionReplayEventType.from_dict(e)
                for e in data.get("event_type_distribution") or []
            ],
            sampled_entity_count=_int(data.get("sampled_entity_count")),
            sampled_entities=[
                ProjectionReplayEntity.from_dict(e) for e in data.get("sampled_entities") or []
            ],
            first_event_at=_opt_str(data.get("first_event_at")),
            last_event_at=_opt_str(data.get("last_event_at")),
            analyzed_at=str(data.get("analyzed_at", "")),
            ready_to_replay=bool(data.get("ready_to_replay", False)),
            checks=[ProjectionReplayCheck.from_dict(c) for c in data.get("checks") or []],
            warnings=[str(w) for w in data.get("warnings") or []],
        )


@dataclass
class ProjectionReplayRun:
    """One tenant-scoped projection replay run."""

    replay_id: str
    projection_name: str
    status: str
    started_at: str
    updated_at: str
    completed_at: Optional[str]
    total_events: int
    processed_events: int
    failed_events: int
    progress_percentage: float
    events_per_second: float
    error_message: Optional[str]

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ProjectionReplayRun:
        return cls(
            replay_id=str(data.get("replay_id", "")),
            projection_name=str(data.get("projection_name", "")),
            status=str(data.get("status", "")),
            started_at=str(data.get("started_at", "")),
            updated_at=str(data.get("updated_at", "")),
            completed_at=_opt_str(data.get("completed_at")),
            total_events=_int(data.get("total_events")),
            processed_events=_int(data.get("processed_events")),
            failed_events=_int(data.get("failed_events")),
            progress_percentage=_float(data.get("progress_percentage")),
            events_per_second=_float(data.get("events_per_second")),
            error_message=_opt_str(data.get("error_message")),
        )


@dataclass
class ConsumerState:
    """A durable consumer: its filters and the WAL offset it acked up to.

    `cursor_position` is `None` for a fresh consumer, which replays from the start.
    """

    consumer_id: str
    event_type_filters: List[str]
    cursor_position: Optional[int]

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ConsumerState:
        position = data.get("cursor_position")
        return cls(
            consumer_id=str(data.get("consumer_id", "")),
            event_type_filters=[str(f) for f in data.get("event_type_filters") or []],
            cursor_position=position if isinstance(position, int) else None,
        )


@dataclass
class ConsumerEvent:
    """A polled event and the WAL offset to ack it at."""

    position: int
    event: Event

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ConsumerEvent:
        # Core sends the event's fields flattened next to `position`.
        return cls(position=_int(data.get("position")), event=Event.from_dict(dict(data)))


@dataclass
class StreamInfo:
    """One stream. The byte and seven-day fields need `with_bytes=True`."""

    stream_id: str
    event_count: int
    last_event_at: Optional[str] = None
    estimated_bytes: Optional[int] = None
    events_last_7d: Optional[int] = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> StreamInfo:
        def opt_int(key: str) -> Optional[int]:
            value = data.get(key)
            return value if isinstance(value, int) and not isinstance(value, bool) else None

        return cls(
            stream_id=str(data.get("stream_id", "")),
            event_count=_int(data.get("event_count")),
            last_event_at=_opt_str(data.get("last_event_at")),
            estimated_bytes=opt_int("estimated_bytes"),
            events_last_7d=opt_int("events_last_7d"),
        )


BYTES_UNAVAILABLE = "bytes_unavailable"
SCAN_INTERRUPTED = "scan_interrupted"
COMPLETENESS_UNKNOWN = "completeness_unknown"


@dataclass
class ListStreamsResponse:
    """The tenant's streams. `total` counts them before `offset` and `limit`.

    `complete` is false when the listing may skip or repeat events, and
    `incomplete` says why: `bytes_unavailable` (sizes asked for but not sent, as
    by a Core older than 0.30), `completeness_unknown` (a plain listing without
    `complete`), `scan_interrupted` (events removed during Core's scan), or
    Core's own `reason` such as `no_tenant`.
    """

    streams: List[StreamInfo]
    total: int
    complete: bool
    incomplete: Optional[str]

    @classmethod
    def judge(cls, data: Mapping[str, Any], with_bytes: bool) -> ListStreamsResponse:
        streams = [StreamInfo.from_dict(s) for s in data.get("streams") or []]
        complete = data.get("complete")
        if not isinstance(complete, bool):
            complete = None
        sized = all(s.estimated_bytes is not None and s.events_last_7d is not None for s in streams)
        incomplete: Optional[str]
        if with_bytes and (complete is None or not sized):
            incomplete = BYTES_UNAVAILABLE
        elif complete is True:
            incomplete = None
        elif complete is False:
            incomplete = _opt_str(data.get("reason")) or SCAN_INTERRUPTED
        else:
            incomplete = COMPLETENESS_UNKNOWN
        return cls(
            streams=streams,
            total=_int(data.get("total")),
            complete=incomplete is None,
            incomplete=incomplete,
        )


@dataclass
class TenantStats:
    """The calling tenant's event census: counts per event type and the time range."""

    event_types: Dict[str, int]
    oldest: Optional[str]
    newest: Optional[str]

"""Synchronous AllSource Event Store client."""

from __future__ import annotations

import time
from typing import TYPE_CHECKING, Any, Callable, Dict, Iterator, List, Mapping, Optional, Sequence, TypeVar, Union

import httpx

from allsource_client import _listing as listing
from allsource_client import _protocol as proto
from allsource_client import _search as search
from allsource_client import _signing as signing
from allsource_client.credentials import CredentialProvider, ProviderAuth, require_one_credential
from allsource_client._queue_core import QueueRequest
from allsource_client.fold import EventFolder, fold_events
from allsource_client.models import (
    ConsumerEvent,
    ConsumerState,
    DetectDuplicatesResponse,
    ListEntitiesResponse,
    ListStreamsResponse,
    ProjectionReplayAnalysis,
    ProjectionReplayRun,
    ProjectionsResponse,
    ReadId,
    TenantStats,
)
from allsource_client.paginate import EntityPaginator, EventPaginator
from allsource_client.queue import Queue, SharedState
from allsource_client.retry import CircuitBreaker, CircuitState, RetryConfig, RetryPolicy
from allsource_client.types import (
    AllSourceError,
    EntityState,
    Event,
    EventList,
    FeedCursor,
    FeedPage,
    NotModified,
    PrimeProjection,
    PrimeProjectionAck,
    PrimeProvenance,
    PrimeSnapshot,
    ReadModelCommit,
    ReadModelPage,
    SyncItem,
    ViewChanges,
    ViewEntitiesPage,
    ViewInfo,
    ViewLatest,
    ViewNotFound,
    ViewRow,
    ViewSummary,
)

if TYPE_CHECKING:
    from allsource_client.assertion import Es256AssertionProvider, SuccessorKey

S = TypeVar("S")


class ReadModel:
    """Handle on one read model: `page` reads rows, `commit` writes them."""

    def __init__(self, client: AllSourceClient, name: str) -> None:
        self._client = client
        self.name = name

    def page(
        self,
        *,
        prefix: Optional[str] = None,
        after: Optional[str] = None,
        limit: Optional[int] = None,
        revision: Optional[int] = None,
    ) -> ReadModelPage:
        """Read one page of rows; `revision` returns `unchanged` when nothing moved."""
        request = proto.read_model_page_request(
            self.name, prefix=prefix, after=after, limit=limit, revision=revision
        )
        return proto.parse_read_model_page(self._client._send(request))

    def commit(self, commit: Union[ReadModelCommit, Mapping[str, Any]]) -> int:
        """Apply changes at `expected_revision` and return the new revision.

        A stale `expected_revision` raises `VersionConflictError`; it is never retried.
        """
        request = proto.read_model_commit_request(self.name, commit)
        return proto.parse_read_model_commit(self._client._send(request))


class AllSourceClient:
    """Synchronous client for the AllSource Event Store API.

    Usage::

        client = AllSourceClient(api_key="as_xxx", base_url="https://api.all-source.xyz")
        event = client.ingest("user.signup", "user-123", {"plan": "pro"})
        events = client.query(event_type="user.signup")

    Pass exactly one of `api_key` and `credential_provider`. The provider is
    called on every request attempt, retries included, and its return value is
    sent as `Authorization: Bearer <token>`.

    Transient failures (408, 500, 502, 503, 504, transport errors) are resent
    per `retry`; a Core restart is ridden through for `retry.unavailable_window`.
    `circuit_breaker_threshold` consecutive failures open the breaker for
    `circuit_breaker_recovery` seconds. A rate-limit refusal (429, or 503 with a
    `scope`) is never resent, and while its `Retry-After` runs every call fails
    fast with `RateLimitedError`. `caller` is sent as `X-Allsource-Caller` on
    every request unless one overrides it. Responses are negotiated with gzip.
    """

    def __init__(
        self,
        api_key: Optional[str] = None,
        base_url: str = "https://api.all-source.xyz",
        timeout: float = 30.0,
        *,
        credential_provider: Optional[CredentialProvider] = None,
        retry: Optional[RetryConfig] = None,
        circuit_breaker_threshold: int = 5,
        circuit_breaker_recovery: float = 30.0,
        caller: Optional[str] = None,
        search_index_wait: float = search.DEFAULT_SEARCH_INDEX_WAIT,
    ) -> None:
        require_one_credential(api_key, credential_provider)
        headers = {"Content-Type": "application/json", **proto.caller_headers(caller)}
        auth: Optional[httpx.Auth] = None
        if credential_provider is not None:
            auth = ProviderAuth(credential_provider)
        else:
            headers["Authorization"] = f"Bearer {api_key}"
        self._base_url = base_url.rstrip("/")
        self._credential: Union[str, CredentialProvider] = (
            credential_provider if credential_provider is not None else str(api_key)
        )
        self._http = httpx.Client(
            base_url=self._base_url,
            headers=headers,
            auth=auth,
            timeout=timeout,
        )
        self._sleep: Callable[[float], None] = time.sleep
        self._queues: Dict[str, SharedState] = {}
        self._search_index_wait = search_index_wait
        self._policy = RetryPolicy(
            retry or RetryConfig(),
            CircuitBreaker(circuit_breaker_threshold, circuit_breaker_recovery),
        )

    def circuit_state(self) -> CircuitState:
        """The circuit breaker's current state."""
        return self._policy.breaker.state()

    def close(self) -> None:
        """Close the underlying HTTP connection."""
        self._http.close()

    def __enter__(self) -> AllSourceClient:
        return self

    def __exit__(self, *args: object) -> None:
        self.close()

    def _send(
        self, request: proto.Request, *, index_wait: Optional[float] = None
    ) -> httpx.Response:
        if index_wait is None:
            run = self._policy.begin(request.method)
        else:
            run = self._policy.begin_search(request.method, index_wait)
        try:
            while True:
                try:
                    response = self._http.request(
                        request.method,
                        request.path,
                        params=request.params or None,
                        json=request.body,
                        headers=request.headers or None,
                    )
                except httpx.TransportError as error:
                    delay = run.failed(error)
                    if delay is None:
                        raise
                else:
                    delay = run.answered(response)
                    if delay is None:
                        return response
                self._sleep(delay)
        finally:
            run.close()

    def _send_queue(self, request: QueueRequest) -> httpx.Response:
        """Send once with the measured body bytes; queues never retry at this layer."""
        extra: Dict[str, Any] = {}
        if request.timeout is not None:
            extra["timeout"] = request.timeout
        return self._http.request(
            request.method,
            request.path,
            params=request.params or None,
            content=request.content,
            headers=request.headers,
            **extra,
        )

    def _queue_shared(self, name: str) -> SharedState:
        return self._queues.setdefault(name, SharedState())

    def _request(self, method: str, path: str, json: Any = None) -> Any:
        return proto.parse_json(self._send(proto.Request(method, path, body=json)))

    # --- Work queues ---

    def queue(self, name: str, **options: Any) -> Queue:
        """A work queue `name` (`^[a-z][a-z0-9_]{0,41}$`) over the view `queue_<name>`.

        Options: `lanes` (default `["default"]`), `lease` (5 min), `max_age`
        (14 days), `max_attempts` (5), `retry_backoff` (30 s), `clock_skew` (5 s),
        `define_view` (True), `page_limit` (20), `max_pages_per_scan` (5); durations
        are `timedelta`. Test seams: `clock`, `sleep`, `new_id`, `start_offset`,
        `random`. The queue name goes into `X-Allsource-Caller` and tenant metrics,
        so it must not carry personal data.
        """
        return Queue(self, name, **options)

    # --- Events ---

    def ingest(
        self,
        event_type: str,
        entity_id: str,
        data: Dict[str, Any],
        *,
        valid_from: Optional[str] = None,
        valid_to: Optional[str] = None,
        expected_version: Optional[int] = None,
        caller: Optional[str] = None,
    ) -> Event:
        """Ingest a single event into the store.

        `valid_from` and `valid_to` (RFC 3339) say when the fact held; Core
        assigns the record time and the caller cannot set it. With
        `expected_version`, the append lands only if the entity is at that
        version, else `VersionConflictError`; it is never retried. `caller`
        is sent as `X-Allsource-Caller` for this request.
        """
        request = proto.ingest_request(
            event_type,
            entity_id,
            data,
            valid_from=valid_from,
            valid_to=valid_to,
            expected_version=expected_version,
            caller=caller,
        )
        return proto.parse_ingest(self._send(request), request.body or {})

    def ingest_batch(
        self,
        events: List[Dict[str, Any]],
    ) -> List[Event]:
        """Ingest a batch of events.

        Each dict should have keys: event_type, entity_id, payload. Event types
        are normalized with `normalize_event_type`. `expected_version` is
        honoured per item and items apply in order, so a batch can land partly.
        """
        request = proto.ingest_batch_request(events)
        sent = request.body["events"] if isinstance(request.body, dict) else events
        return proto.parse_ingest_batch(self._send(request), sent)

    def query_events(
        self,
        *,
        event_type: Optional[str] = None,
        entity_id: Optional[str] = None,
        event_type_prefix: Optional[str] = None,
        since: Optional[str] = None,
        until: Optional[str] = None,
        as_of: Optional[str] = None,
        as_of_valid: Optional[str] = None,
        since_valid: Optional[str] = None,
        until_valid: Optional[str] = None,
        payload_filter: Optional[Mapping[str, Any]] = None,
        order: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
        if_none_match: Optional[str] = None,
        caller: Optional[str] = None,
        read_id: Optional[ReadId] = None,
    ) -> Union[EventList, NotModified]:
        """Query events. `entity_version` is set when filtering by `entity_id`.

        `since`, `until` and `as_of` bound record time; the `*_valid` arguments bound valid time.
        Returns `NotModified` when `if_none_match` still matches. The response
        headers are in `.meta`. `caller` overrides the client's
        `X-Allsource-Caller`; `read_id` is sent as `X-Allsource-Read-Id`.
        """
        request = proto.query_events_request(
            event_type=event_type,
            entity_id=entity_id,
            event_type_prefix=event_type_prefix,
            since=since,
            until=until,
            as_of=as_of,
            as_of_valid=as_of_valid,
            since_valid=since_valid,
            until_valid=until_valid,
            payload_filter=payload_filter,
            order=order,
            limit=limit,
            offset=offset,
            if_none_match=if_none_match,
            caller=caller,
            read_id=read_id,
        )
        return proto.parse_query_events(self._send(request))

    def query_events_paged(
        self,
        *,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
        read_id: Optional[ReadId] = None,
        **filters: Any,
    ) -> EventPaginator:
        """Walk `query_events` page by page.

        `limit` (default 100) is the page size and `offset` the starting offset;
        `filters` are the other `query_events` arguments. Every page carries the
        same `read_id`, a fresh one unless given.
        """
        return EventPaginator(self, filters, limit, offset, read_id)

    def query(
        self,
        *,
        event_type: Optional[str] = None,
        entity_id: Optional[str] = None,
        event_type_prefix: Optional[str] = None,
        since: Optional[str] = None,
        until: Optional[str] = None,
        order: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
    ) -> EventList:
        """Query events with optional filters."""
        result = self.query_events(
            event_type=event_type,
            entity_id=entity_id,
            event_type_prefix=event_type_prefix,
            since=since,
            until=until,
            order=order,
            limit=limit,
            offset=offset,
        )
        assert isinstance(result, EventList)
        return result

    def get_events_by_entity(self, entity_id: str) -> EventList:
        """Get all events for a specific entity."""
        return self.query(entity_id=entity_id)

    get_entity_events = get_events_by_entity

    # --- Entities ---

    def list_entities(
        self,
        *,
        event_type_prefix: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
        order: Optional[str] = None,
    ) -> ListEntitiesResponse:
        """Distinct entities, most recently active first unless `order="asc"`.

        The order is total (ties broken by `entity_id`), so `limit`/`offset`
        paging is stable; see `list_entities_paged`.
        """
        request = listing.list_entities_request(
            event_type_prefix=event_type_prefix, limit=limit, offset=offset, order=order
        )
        return listing.parse_list_entities(self._send(request))

    def list_entities_paged(
        self,
        *,
        event_type_prefix: Optional[str] = None,
        order: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
    ) -> EntityPaginator:
        """Walk `list_entities` page by page; `limit` (default 100) is the page size."""
        filters = {"event_type_prefix": event_type_prefix, "order": order}
        return EntityPaginator(self, filters, limit, offset)

    def detect_duplicates(
        self,
        event_type_prefix: str,
        group_by: str,
        *,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
    ) -> DetectDuplicatesResponse:
        """Entities sharing the values of the `group_by` payload fields, within `event_type_prefix`."""
        request = listing.detect_duplicates_request(
            event_type_prefix, group_by, limit=limit, offset=offset
        )
        return listing.parse_detect_duplicates(self._send(request))

    # --- Projections and replays ---

    def list_projections(self) -> ProjectionsResponse:
        return listing.parse_projections(self._send(listing.list_projections_request()))

    def analyze_projection_replay(self, projection_name: str) -> ProjectionReplayAnalysis:
        """Analyze one enabled tenant projection without changing events or state."""
        request = listing.replay_preview_request(projection_name)
        return listing.parse_replay_analysis(self._send(request))

    def start_projection_replay(self, projection_name: str) -> ProjectionReplayRun:
        """Start an atomic rebuild of one enabled tenant projection."""
        request = listing.replay_start_request(projection_name)
        return listing.parse_replay_run(self._send(request))

    def list_projection_replays(self) -> List[ProjectionReplayRun]:
        """The authenticated tenant's replay runs."""
        return listing.parse_replay_runs(self._send(listing.replay_list_request()))

    def get_projection_replay(self, replay_id: str) -> ProjectionReplayRun:
        return listing.parse_replay_run(self._send(listing.replay_get_request(replay_id)))

    def cancel_projection_replay(self, replay_id: str) -> ProjectionReplayRun:
        """Cancel a running rebuild without publishing its partial generation."""
        return listing.parse_replay_run(self._send(listing.replay_cancel_request(replay_id)))

    # --- Durable consumers ---

    def register_consumer(
        self, consumer_id: str, event_type_filters: Sequence[str] = ()
    ) -> ConsumerState:
        """Register a durable consumer; Core tracks its WAL position server-side."""
        request = listing.register_consumer_request(consumer_id, event_type_filters)
        return listing.parse_consumer(self._send(request))

    def get_consumer(self, consumer_id: str) -> ConsumerState:
        return listing.parse_consumer(self._send(listing.get_consumer_request(consumer_id)))

    def poll_consumer_events(
        self, consumer_id: str, limit: Optional[int] = None
    ) -> List[ConsumerEvent]:
        """Events since the consumer's last ack. Unacked, the next poll returns them again."""
        request = listing.poll_consumer_request(consumer_id, limit)
        return listing.parse_consumer_events(self._send(request))

    def ack_consumer(self, consumer_id: str, position: int) -> None:
        """Advance the consumer's cursor to `position`; reconnects replay from `position + 1`."""
        proto.parse_json(self._send(listing.ack_consumer_request(consumer_id, position)))

    def save_checkpoint(self, worker_name: str, position: int) -> None:
        """Persist a projection worker's checkpoint: an ack of `position`."""
        self.ack_consumer(worker_name, position)

    def load_checkpoint(self, worker_name: str) -> Optional[int]:
        """A worker's last checkpoint; `None` for a fresh worker."""
        return self.get_consumer(worker_name).cursor_position

    # --- Streams ---

    def list_streams(
        self,
        *,
        with_bytes: bool = False,
        sort: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
    ) -> ListStreamsResponse:
        """The calling tenant's streams. `with_bytes` sizes each; `sort` is `events` or `bytes`."""
        request = listing.list_streams_request(
            with_bytes=with_bytes, sort=sort, limit=limit, offset=offset
        )
        return listing.parse_list_streams(self._send(request), with_bytes)

    def tenant_stats(self) -> TenantStats:
        """Per-event-type counts and the time range of the calling tenant's events."""
        return listing.parse_tenant_stats(self._send(listing.tenant_stats_request()))

    # --- Search ---

    def search_hybrid(
        self,
        query: str,
        *,
        limit: Optional[int] = None,
        event_type: Optional[str] = None,
        entity_id: Optional[str] = None,
        semantic_weight: Optional[float] = None,
        keyword_weight: Optional[float] = None,
    ) -> search.SearchResult:
        """Hybrid (semantic plus keyword) search over the calling tenant's resident events.

        The first search enrolls the tenant; while its index builds, `503
        index_building` is waited out for `search_index_wait` seconds, then
        `SearchIndexBuildingError` is raised. `SearchCapacityError` and
        `SearchUnavailableError` are raised without retry. Search failures never
        count toward the circuit breaker.
        """
        request = search.hybrid_request(
            query,
            limit=limit,
            event_type=event_type,
            entity_id=entity_id,
            semantic_weight=semantic_weight,
            keyword_weight=keyword_weight,
        )
        return search.parse_search(self._send(request, index_wait=self._search_index_wait))

    def search_semantic(
        self,
        query: str,
        *,
        limit: Optional[int] = None,
        event_type: Optional[str] = None,
        min_similarity: Optional[float] = None,
    ) -> search.SearchResult:
        """Semantic search over the calling tenant's resident events; same retry rules as `search_hybrid`."""
        request = search.semantic_request(
            query, limit=limit, event_type=event_type, min_similarity=min_similarity
        )
        return search.parse_search(self._send(request, index_wait=self._search_index_wait))

    # --- Approval-gated signing (ADR-026) ---

    def _send_signing(self, request: proto.Request, *, retry_rate_limit_once: bool = False) -> httpx.Response:
        """Send with no retries and no circuit breaker. Only a filing resends, once, after
        `Retry-After` on `signing_rate_limited`; approve, reject and cancel never repeat.
        Every write carries a fresh assertion (`signing.single_use_auth`)."""
        retried = False
        while True:
            response = self._http.request(
                request.method,
                request.path,
                params=request.params or None,
                json=request.body,
                headers=request.headers or None,
                auth=signing.single_use_auth(self._credential, request.method),
            )
            wait = signing.rate_limit_wait(response) if retry_rate_limit_once and not retried else None
            if wait is None:
                return response
            retried = True
            self._sleep(wait)

    def file_signature_request(
        self,
        *,
        key_alias: str,
        payload_digest: str,
        payload_size: int,
        purpose: str,
        subject: str,
        on_behalf_of: Dict[str, str],
        expires_in_seconds: Optional[int] = None,
        client_request_id: Optional[str] = None,
    ) -> signing.FiledSignatureRequest:
        """File a signature request with a request key; `created` is False for an
        idempotent hit. Honours `Retry-After` once on `signing_rate_limited`."""
        request = signing.file_request(
            key_alias=key_alias,
            payload_digest=payload_digest,
            payload_size=payload_size,
            purpose=purpose,
            subject=subject,
            on_behalf_of=on_behalf_of,
            expires_in_seconds=expires_in_seconds,
            client_request_id=client_request_id,
        )
        return signing.parse_filed(self._send_signing(request, retry_rate_limit_once=True))

    def get_signature_request(self, request_id: str) -> signing.SignatureRequest:
        return signing.parse_request(
            self._send_signing(proto.Request("GET", signing.request_path(request_id)))
        )

    def list_signature_requests(
        self,
        *,
        state: Optional[str] = None,
        purpose: Optional[str] = None,
        limit: Optional[int] = None,
        after: Optional[str] = None,
    ) -> signing.SignatureRequestPage:
        """Requests oldest `requested_at` first; pass `next` back as `after`."""
        request = signing.list_request(state=state, purpose=purpose, limit=limit, after=after)
        return signing.parse_page(self._send_signing(request))

    def approve_signature_request(
        self,
        request_id: str,
        *,
        payload_digest: str,
        payload: bytes,
        subject: str,
        display: str,
        session_kind: str = "human",
    ) -> signing.SignatureRequest:
        """Approve with an approve key, from a human session only, resending the exact
        payload. Returns the issued request with its signature. Never retried."""
        request = signing.approve_request(
            request_id,
            payload_digest=payload_digest,
            payload=payload,
            subject=subject,
            display=display,
            session_kind=session_kind,
        )
        return signing.parse_request(self._send_signing(request))

    def reject_signature_request(
        self,
        request_id: str,
        *,
        payload_digest: str,
        reason: str,
        subject: str,
        display: str,
        session_kind: str = "human",
    ) -> signing.SignatureRequest:
        """Reject with an approve key. Never retried."""
        request = signing.reject_request(
            request_id,
            payload_digest=payload_digest,
            reason=reason,
            subject=subject,
            display=display,
            session_kind=session_kind,
        )
        return signing.parse_request(self._send_signing(request))

    def cancel_signature_request(self, request_id: str) -> signing.SignatureRequest:
        """Cancel a pending request this client filed. Never retried."""
        request = proto.Request("POST", signing.request_path(request_id, "cancel"))
        return signing.parse_request(self._send_signing(request))

    def get_signing_key(self, alias: str) -> signing.SigningKey:
        path = "/api/v1/signing/keys/" + proto.segment(alias)
        return signing.parse_key(self._send_signing(proto.Request("GET", path)))

    def list_signing_keys(self) -> List[signing.SigningKey]:
        return signing.parse_keys(
            self._send_signing(proto.Request("GET", "/api/v1/signing/keys"))
        )

    def get_events_by_type(self, event_type: str) -> EventList:
        """Get all events of a specific type."""
        return self.query(event_type=event_type)

    def query_and_fold(
        self,
        folder: EventFolder[S],
        *,
        event_type: Optional[str] = None,
        entity_id: Optional[str] = None,
        event_type_prefix: Optional[str] = None,
        since: Optional[str] = None,
        until: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> Optional[S]:
        """Query events and fold them client-side with `folder`."""
        result = self.query(
            event_type=event_type,
            entity_id=entity_id,
            event_type_prefix=event_type_prefix,
            since=since,
            until=until,
            limit=limit,
        )
        return fold_events(folder, result.events)

    def entity_state(
        self,
        entity_id: str,
        *,
        as_of: Optional[str] = None,
        as_of_valid: Optional[str] = None,
        history: bool = False,
        if_none_match: Optional[str] = None,
    ) -> Union[EntityState, NotModified]:
        """Folded state of one entity, without history unless `history=True`."""
        request = proto.entity_state_request(
            entity_id,
            as_of=as_of,
            as_of_valid=as_of_valid,
            history=history,
            if_none_match=if_none_match,
        )
        return proto.parse_entity_state(self._send(request))

    # --- Event feed and read models ---

    def feed(
        self,
        *,
        cursor: Optional[FeedCursor] = None,
        prefixes: Optional[Sequence[str]] = None,
        entity_id: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> FeedPage:
        """Read one feed page; resume from `page.next_cursor`.

        Raises `EpochChangedError` when the feed generation changed.
        """
        request = proto.feed_request(
            cursor=cursor, prefixes=prefixes, entity_id=entity_id, limit=limit
        )
        return proto.parse_feed(self._send(request))

    def read_model(self, name: str) -> ReadModel:
        """Handle on the read model `name`."""
        return ReadModel(self, name)

    # --- Views ---

    def define_view(self, view: str, definition: Mapping[str, Any]) -> ViewInfo:
        """Create or replace a view definition. Raises `InvalidViewError` when rejected."""
        return proto.parse_view_info(self._send(proto.define_view_request(view, definition)))

    def get_view(self, view: str) -> ViewInfo:
        """Read a view's definition and fold progress."""
        return proto.parse_view_info(self._send(proto.get_view_request(view)))

    def delete_view(self, view: str) -> None:
        """Remove a view's definition and rows."""
        proto.parse_empty(self._send(proto.delete_view_request(view)))

    def list_views(self) -> List[ViewSummary]:
        """List the tenant's views."""
        return proto.parse_views_list(self._send(proto.list_views_request()))

    def latest(
        self,
        view: str,
        key: str,
        *,
        if_none_match: Optional[str] = None,
    ) -> Union[ViewLatest, ViewNotFound, NotModified]:
        """Latest state of one view row."""
        request = proto.latest_request(view, key, if_none_match=if_none_match)
        return proto.parse_latest(self._send(request), view, key)

    def latest_many(
        self,
        view: str,
        *,
        prefix: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> Iterator[ViewRow]:
        """Every row of a view, following `next` across pages."""
        after: Optional[str] = None
        while True:
            request = proto.view_entities_request(view, prefix=prefix, after=after, limit=limit)
            page = proto.parse_view_entities(self._send(request))
            yield from page.rows
            if page.next is None:
                return
            after = page.next

    def view_entities(
        self,
        view: str,
        *,
        prefix: Optional[str] = None,
        after: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> ViewEntitiesPage:
        """One page of a view's rows; pass `page.next` as `after` for the next."""
        request = proto.view_entities_request(view, prefix=prefix, after=after, limit=limit)
        return proto.parse_view_entities(self._send(request))

    def view_changes(
        self,
        view: str,
        *,
        after: int,
        limit: Optional[int] = None,
        wait: Optional[int] = None,
    ) -> ViewChanges:
        """Rows written after revision `after`. Raises `ViewResetError` past a reset."""
        request = proto.view_changes_request(view, after=after, limit=limit, wait=wait)
        return proto.parse_view_changes(self._send(request))

    def sync(
        self,
        view: str,
        *,
        checkpoint: Optional[int] = None,
        wait: int = 20,
        prefix: Optional[str] = None,
        page_limit: Optional[int] = None,
        changes_limit: Optional[int] = None,
        follow: bool = True,
    ) -> Iterator[SyncItem]:
        """Snapshot a view (skipped when `checkpoint` is given), then follow its changes.

        Yields upserts, deletes and checkpoints; store each `SyncCheckpoint.revision`
        and pass it back as `checkpoint` to resume. A `SyncReset` precedes a
        re-snapshot. `follow=False` stops once caught up.
        """
        plan = proto.ViewSync(
            view,
            checkpoint=checkpoint,
            wait=wait,
            prefix=prefix,
            page_limit=page_limit,
            changes_limit=changes_limit,
            follow=follow,
        )
        while not plan.done:
            response = self._send(plan.request())
            delay = proto.retry_after_delay(response)
            if delay is not None:
                self._sleep(delay)
                self._policy.forget_rate_limit()
                continue
            yield from plan.accept(response)

    # --- Prime ---

    def list_prime_projections(self) -> List[PrimeProjection]:
        """List all Prime projection definitions."""
        result = self._request("GET", "/api/v1/prime/projections")
        data = result.get("data", result)
        if isinstance(data, list):
            return [PrimeProjection.from_dict(p) for p in data]
        return []

    def define_prime_projection(
        self,
        entity_type: str,
        field_policies: Dict[str, str],
    ) -> PrimeProjectionAck:
        """Define (or update) a Prime projection for an entity type."""
        result = self._request(
            "POST",
            "/api/v1/prime/projections",
            json={"entity_type": entity_type, "field_policies": field_policies},
        )
        data = result.get("data", result)
        return PrimeProjectionAck.from_dict(data)

    def project_node(self, node_id: str) -> PrimeSnapshot:
        """Project the current snapshot for a Prime node."""
        result = self._request("POST", f"/api/v1/prime/nodes/{node_id}/project")
        data = result.get("data", result)
        return PrimeSnapshot.from_dict(data)

    def node_field_provenance(
        self,
        node_id: str,
        field: str,
    ) -> Optional[PrimeProvenance]:
        """Get provenance for a single projected field of a Prime node.

        Returns None if no provenance exists for the field (404).
        """
        try:
            result = self._request(
                "GET",
                f"/api/v1/prime/nodes/{node_id}/fields/{field}/provenance",
            )
        except AllSourceError as e:
            if e.status_code == 404:
                return None
            raise
        data = result.get("data", result)
        return PrimeProvenance.from_dict(data)

    # --- Client keys ---

    def rotate_client_key(
        self,
        parent: Es256AssertionProvider,
        successor: SuccessorKey,
        scopes: Sequence[str],
        *,
        revoke_self: bool = False,
    ) -> Dict[str, Any]:
        """Register `successor` as a new client key, authenticated by `parent` alone.

        Sends `POST /api/v1/tenants/{tenant}/client-keys` with `parent`'s
        assertion as the bearer (not the client's credential) and a proof signed
        by each key. The successor inherits the parent's `client_id` and gets
        `scopes`, a non-empty subset of the parent's. With `revoke_self` the
        parent is revoked in the same write. Returns the gateway's answer
        (`kid`, `tenant_id`, `client_id`, `scopes`, `source`, `revoked_kid`).
        A refusal raises `AllSourceError` carrying the gateway's `error` code.
        """
        from allsource_client.assertion import rotation_request

        request = rotation_request(parent, successor, scopes, revoke_self)
        return proto.parse_json(self._send_signed(request))  # type: ignore[no-any-return]

    def revoke_own_client_key(self, key: Es256AssertionProvider) -> Dict[str, Any]:
        """Revoke `key` with its own credential and an `AllSource-Key-Proof` header.

        A self-revocation never revokes the key's successors.
        """
        from allsource_client.assertion import revoke_request

        return proto.parse_json(self._send_signed(revoke_request(key)))  # type: ignore[no-any-return]

    def _send_signed(self, request: proto.Request) -> httpx.Response:
        # The request carries its own bearer; the client's auth would replace it.
        return self._http.request(
            request.method,
            request.path,
            json=request.body,
            headers=request.headers,
            auth=None,
        )

    # --- Health ---

    def health(self) -> Dict[str, Any]:
        """Check API health."""
        return self._request("GET", "/health")  # type: ignore[no-any-return]


class QueryClient(AllSourceClient):
    """An `AllSourceClient` for traffic through the Query Service or gateway (Core's `:3902` side).

    Use it for multi-tenant and external callers: the Query Service applies the
    API key cache, tenant context, rate limits and quota before forwarding to
    Core. Every method of `AllSourceClient` is available.
    """


class CoreClient(AllSourceClient):
    """An `AllSourceClient` pointed straight at Core (`:3900`): one hop, no rate or quota layer.

    Use it for co-located services doing writes, durable consumers and
    projection workers. Every method of `AllSourceClient` is available.
    """

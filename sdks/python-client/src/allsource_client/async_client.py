"""Asynchronous AllSource Event Store client."""

from __future__ import annotations

import asyncio
from typing import (
    TYPE_CHECKING,
    Any,
    AsyncIterator,
    Awaitable,
    Callable,
    Dict,
    List,
    Mapping,
    Optional,
    Sequence,
    TypeVar,
    Union,
)

import httpx

from allsource_client import _listing as listing
from allsource_client import _protocol as proto
from allsource_client import _search as search
from allsource_client import _signing as signing
from allsource_client._queue_core import QueueRequest
from allsource_client.async_queue import AsyncQueue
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
from allsource_client.paginate import AsyncEntityPaginator, AsyncEventPaginator
from allsource_client.retry import CircuitBreaker, CircuitState, RetryConfig, RetryPolicy
from allsource_client.queue import SharedState
from allsource_client.credentials import AsyncCredentialProvider, ProviderAuth, require_one_credential
from allsource_client.fold import EventFolder, fold_events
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


class AsyncReadModel:
    """Handle on one read model: `page` reads rows, `commit` writes them."""

    def __init__(self, client: AllSourceAsyncClient, name: str) -> None:
        self._client = client
        self.name = name

    async def page(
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
        return proto.parse_read_model_page(await self._client._send(request))

    async def commit(self, commit: Union[ReadModelCommit, Mapping[str, Any]]) -> int:
        """Apply changes at `expected_revision` and return the new revision.

        A stale `expected_revision` raises `VersionConflictError`; it is never retried.
        """
        request = proto.read_model_commit_request(self.name, commit)
        return proto.parse_read_model_commit(await self._client._send(request))


class AllSourceAsyncClient:
    """Async client for the AllSource Event Store API.

    Usage::

        async with AllSourceAsyncClient(api_key="as_xxx") as client:
            event = await client.ingest("user.signup", "user-123", {"plan": "pro"})
            events = await client.query(event_type="user.signup")

    Pass exactly one of `api_key` and `credential_provider`. The provider may
    return a string or an awaitable of one; it is called on every request
    attempt, retries included, and its value is sent as
    `Authorization: Bearer <token>`.

    Retry, Core-restart ride-through, circuit breaking, rate-limit fast-fail,
    `caller` and gzip behave as on `AllSourceClient`.
    """

    def __init__(
        self,
        api_key: Optional[str] = None,
        base_url: str = "https://api.all-source.xyz",
        timeout: float = 30.0,
        *,
        credential_provider: Optional[AsyncCredentialProvider] = None,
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
        self._credential: Union[str, AsyncCredentialProvider] = (
            credential_provider if credential_provider is not None else str(api_key)
        )
        self._http = httpx.AsyncClient(
            base_url=self._base_url,
            headers=headers,
            auth=auth,
            timeout=timeout,
        )
        self._sleep: Callable[[float], Awaitable[None]] = asyncio.sleep
        self._queues: Dict[str, SharedState] = {}
        self._search_index_wait = search_index_wait
        self._policy = RetryPolicy(
            retry or RetryConfig(),
            CircuitBreaker(circuit_breaker_threshold, circuit_breaker_recovery),
        )

    def circuit_state(self) -> CircuitState:
        """The circuit breaker's current state."""
        return self._policy.breaker.state()

    async def close(self) -> None:
        """Close the underlying HTTP connection."""
        await self._http.aclose()

    async def __aenter__(self) -> AllSourceAsyncClient:
        return self

    async def __aexit__(self, *args: object) -> None:
        await self.close()

    async def _send(
        self, request: proto.Request, *, index_wait: Optional[float] = None
    ) -> httpx.Response:
        if index_wait is None:
            run = self._policy.begin(request.method)
        else:
            run = self._policy.begin_search(request.method, index_wait)
        try:
            while True:
                try:
                    response = await self._http.request(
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
                await self._sleep(delay)
        finally:
            run.close()

    async def _send_queue(self, request: QueueRequest) -> httpx.Response:
        """Send once with the measured body bytes; queues never retry at this layer."""
        extra: Dict[str, Any] = {}
        if request.timeout is not None:
            extra["timeout"] = request.timeout
        return await self._http.request(
            request.method,
            request.path,
            params=request.params or None,
            content=request.content,
            headers=request.headers,
            **extra,
        )

    def _queue_shared(self, name: str) -> SharedState:
        return self._queues.setdefault(name, SharedState())

    async def _request(self, method: str, path: str, json: Any = None) -> Any:
        return proto.parse_json(await self._send(proto.Request(method, path, body=json)))

    # --- Work queues ---

    def queue(self, name: str, **options: Any) -> AsyncQueue:
        """A work queue `name` (`^[a-z][a-z0-9_]{0,41}$`) over the view `queue_<name>`.

        Options as `AllSourceClient.queue`; the `sleep` seam is
        `Callable[[timedelta], Awaitable[None]]`. The queue name goes into
        `X-Allsource-Caller` and tenant metrics, so it must not carry personal data.
        """
        return AsyncQueue(self, name, **options)

    # --- Events ---

    async def ingest(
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
        return proto.parse_ingest(await self._send(request), request.body or {})

    async def ingest_batch(
        self,
        events: List[Dict[str, Any]],
    ) -> List[Event]:
        """Ingest a batch of events; event types are normalized as on `AllSourceClient`."""
        request = proto.ingest_batch_request(events)
        sent = request.body["events"] if isinstance(request.body, dict) else events
        return proto.parse_ingest_batch(await self._send(request), sent)

    async def query_events(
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
        return proto.parse_query_events(await self._send(request))

    def query_events_paged(
        self,
        *,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
        read_id: Optional[ReadId] = None,
        **filters: Any,
    ) -> AsyncEventPaginator:
        """Walk `query_events` page by page.

        `limit` (default 100) is the page size and `offset` the starting offset;
        `filters` are the other `query_events` arguments. Every page carries the
        same `read_id`, a fresh one unless given.
        """
        return AsyncEventPaginator(self, filters, limit, offset, read_id)


    async def query(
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
        result = await self.query_events(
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

    async def get_events_by_entity(self, entity_id: str) -> EventList:
        """Get all events for a specific entity."""
        return await self.query(entity_id=entity_id)

    get_entity_events = get_events_by_entity

    # --- Entities ---

    async def list_entities(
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
        return listing.parse_list_entities(await self._send(request))

    def list_entities_paged(
        self,
        *,
        event_type_prefix: Optional[str] = None,
        order: Optional[str] = None,
        limit: Optional[int] = None,
        offset: Optional[int] = None,
    ) -> AsyncEntityPaginator:
        """Walk `list_entities` page by page; `limit` (default 100) is the page size."""
        filters = {"event_type_prefix": event_type_prefix, "order": order}
        return AsyncEntityPaginator(self, filters, limit, offset)

    async def detect_duplicates(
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
        return listing.parse_detect_duplicates(await self._send(request))

    # --- Projections and replays ---

    async def list_projections(self) -> ProjectionsResponse:
        return listing.parse_projections(await self._send(listing.list_projections_request()))

    async def analyze_projection_replay(self, projection_name: str) -> ProjectionReplayAnalysis:
        """Analyze one enabled tenant projection without changing events or state."""
        request = listing.replay_preview_request(projection_name)
        return listing.parse_replay_analysis(await self._send(request))

    async def start_projection_replay(self, projection_name: str) -> ProjectionReplayRun:
        """Start an atomic rebuild of one enabled tenant projection."""
        request = listing.replay_start_request(projection_name)
        return listing.parse_replay_run(await self._send(request))

    async def list_projection_replays(self) -> List[ProjectionReplayRun]:
        """The authenticated tenant's replay runs."""
        return listing.parse_replay_runs(await self._send(listing.replay_list_request()))

    async def get_projection_replay(self, replay_id: str) -> ProjectionReplayRun:
        return listing.parse_replay_run(await self._send(listing.replay_get_request(replay_id)))

    async def cancel_projection_replay(self, replay_id: str) -> ProjectionReplayRun:
        """Cancel a running rebuild without publishing its partial generation."""
        return listing.parse_replay_run(await self._send(listing.replay_cancel_request(replay_id)))

    # --- Durable consumers ---

    async def register_consumer(
        self, consumer_id: str, event_type_filters: Sequence[str] = ()
    ) -> ConsumerState:
        """Register a durable consumer; Core tracks its WAL position server-side."""
        request = listing.register_consumer_request(consumer_id, event_type_filters)
        return listing.parse_consumer(await self._send(request))

    async def get_consumer(self, consumer_id: str) -> ConsumerState:
        return listing.parse_consumer(await self._send(listing.get_consumer_request(consumer_id)))

    async def poll_consumer_events(
        self, consumer_id: str, limit: Optional[int] = None
    ) -> List[ConsumerEvent]:
        """Events since the consumer's last ack. Unacked, the next poll returns them again."""
        request = listing.poll_consumer_request(consumer_id, limit)
        return listing.parse_consumer_events(await self._send(request))

    async def ack_consumer(self, consumer_id: str, position: int) -> None:
        """Advance the consumer's cursor to `position`; reconnects replay from `position + 1`."""
        proto.parse_json(await self._send(listing.ack_consumer_request(consumer_id, position)))

    async def save_checkpoint(self, worker_name: str, position: int) -> None:
        """Persist a projection worker's checkpoint: an ack of `position`."""
        await self.ack_consumer(worker_name, position)

    async def load_checkpoint(self, worker_name: str) -> Optional[int]:
        """A worker's last checkpoint; `None` for a fresh worker."""
        return (await self.get_consumer(worker_name)).cursor_position

    # --- Streams ---

    async def list_streams(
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
        return listing.parse_list_streams(await self._send(request), with_bytes)

    async def tenant_stats(self) -> TenantStats:
        """Per-event-type counts and the time range of the calling tenant's events."""
        return listing.parse_tenant_stats(await self._send(listing.tenant_stats_request()))


    # --- Search ---

    async def search_hybrid(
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
        return search.parse_search(await self._send(request, index_wait=self._search_index_wait))

    async def search_semantic(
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
        return search.parse_search(await self._send(request, index_wait=self._search_index_wait))

    # --- Approval-gated signing (ADR-026) ---

    async def _send_signing(self, request: proto.Request, *, retry_rate_limit_once: bool = False) -> httpx.Response:
        """Send with no retries and no circuit breaker. Only a filing resends, once, after
        `Retry-After` on `signing_rate_limited`; approve, reject and cancel never repeat.
        Every write carries a fresh assertion (`signing.single_use_auth`)."""
        retried = False
        while True:
            response = await self._http.request(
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
            await self._sleep(wait)

    async def file_signature_request(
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
        return signing.parse_filed(await self._send_signing(request, retry_rate_limit_once=True))

    async def get_signature_request(self, request_id: str) -> signing.SignatureRequest:
        return signing.parse_request(
            await self._send_signing(proto.Request("GET", signing.request_path(request_id)))
        )

    async def list_signature_requests(
        self,
        *,
        state: Optional[str] = None,
        purpose: Optional[str] = None,
        limit: Optional[int] = None,
        after: Optional[str] = None,
    ) -> signing.SignatureRequestPage:
        """Requests oldest `requested_at` first; pass `next` back as `after`."""
        request = signing.list_request(state=state, purpose=purpose, limit=limit, after=after)
        return signing.parse_page(await self._send_signing(request))

    async def approve_signature_request(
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
        return signing.parse_request(await self._send_signing(request))

    async def reject_signature_request(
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
        return signing.parse_request(await self._send_signing(request))

    async def cancel_signature_request(self, request_id: str) -> signing.SignatureRequest:
        """Cancel a pending request this client filed. Never retried."""
        request = proto.Request("POST", signing.request_path(request_id, "cancel"))
        return signing.parse_request(await self._send_signing(request))

    async def get_signing_key(self, alias: str) -> signing.SigningKey:
        path = "/api/v1/signing/keys/" + proto.segment(alias)
        return signing.parse_key(await self._send_signing(proto.Request("GET", path)))

    async def list_signing_keys(self) -> List[signing.SigningKey]:
        return signing.parse_keys(
            await self._send_signing(proto.Request("GET", "/api/v1/signing/keys"))
        )

    async def get_events_by_type(self, event_type: str) -> EventList:
        """Get all events of a specific type."""
        return await self.query(event_type=event_type)

    async def query_and_fold(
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
        result = await self.query(
            event_type=event_type,
            entity_id=entity_id,
            event_type_prefix=event_type_prefix,
            since=since,
            until=until,
            limit=limit,
        )
        return fold_events(folder, result.events)

    async def entity_state(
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
        return proto.parse_entity_state(await self._send(request))

    # --- Event feed and read models ---

    async def feed(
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
        return proto.parse_feed(await self._send(request))

    def read_model(self, name: str) -> AsyncReadModel:
        """Handle on the read model `name`."""
        return AsyncReadModel(self, name)

    # --- Views ---

    async def define_view(self, view: str, definition: Mapping[str, Any]) -> ViewInfo:
        """Create or replace a view definition. Raises `InvalidViewError` when rejected."""
        response = await self._send(proto.define_view_request(view, definition))
        return proto.parse_view_info(response)

    async def get_view(self, view: str) -> ViewInfo:
        """Read a view's definition and fold progress."""
        return proto.parse_view_info(await self._send(proto.get_view_request(view)))

    async def delete_view(self, view: str) -> None:
        """Remove a view's definition and rows."""
        proto.parse_empty(await self._send(proto.delete_view_request(view)))

    async def list_views(self) -> List[ViewSummary]:
        """List the tenant's views."""
        return proto.parse_views_list(await self._send(proto.list_views_request()))

    async def latest(
        self,
        view: str,
        key: str,
        *,
        if_none_match: Optional[str] = None,
    ) -> Union[ViewLatest, ViewNotFound, NotModified]:
        """Latest state of one view row."""
        request = proto.latest_request(view, key, if_none_match=if_none_match)
        return proto.parse_latest(await self._send(request), view, key)

    async def latest_many(
        self,
        view: str,
        *,
        prefix: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> AsyncIterator[ViewRow]:
        """Every row of a view, following `next` across pages."""
        after: Optional[str] = None
        while True:
            request = proto.view_entities_request(view, prefix=prefix, after=after, limit=limit)
            page = proto.parse_view_entities(await self._send(request))
            for row in page.rows:
                yield row
            if page.next is None:
                return
            after = page.next

    async def view_entities(
        self,
        view: str,
        *,
        prefix: Optional[str] = None,
        after: Optional[str] = None,
        limit: Optional[int] = None,
    ) -> ViewEntitiesPage:
        """One page of a view's rows; pass `page.next` as `after` for the next."""
        request = proto.view_entities_request(view, prefix=prefix, after=after, limit=limit)
        return proto.parse_view_entities(await self._send(request))

    async def view_changes(
        self,
        view: str,
        *,
        after: int,
        limit: Optional[int] = None,
        wait: Optional[int] = None,
    ) -> ViewChanges:
        """Rows written after revision `after`. Raises `ViewResetError` past a reset."""
        request = proto.view_changes_request(view, after=after, limit=limit, wait=wait)
        return proto.parse_view_changes(await self._send(request))

    async def sync(
        self,
        view: str,
        *,
        checkpoint: Optional[int] = None,
        wait: int = 20,
        prefix: Optional[str] = None,
        page_limit: Optional[int] = None,
        changes_limit: Optional[int] = None,
        follow: bool = True,
    ) -> AsyncIterator[SyncItem]:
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
            response = await self._send(plan.request())
            delay = proto.retry_after_delay(response)
            if delay is not None:
                await self._sleep(delay)
                self._policy.forget_rate_limit()
                continue
            for item in plan.accept(response):
                yield item

    # --- Prime ---

    async def list_prime_projections(self) -> List[PrimeProjection]:
        """List all Prime projection definitions."""
        result = await self._request("GET", "/api/v1/prime/projections")
        data = result.get("data", result)
        if isinstance(data, list):
            return [PrimeProjection.from_dict(p) for p in data]
        return []

    async def define_prime_projection(
        self,
        entity_type: str,
        field_policies: Dict[str, str],
    ) -> PrimeProjectionAck:
        """Define (or update) a Prime projection for an entity type."""
        result = await self._request(
            "POST",
            "/api/v1/prime/projections",
            json={"entity_type": entity_type, "field_policies": field_policies},
        )
        data = result.get("data", result)
        return PrimeProjectionAck.from_dict(data)

    async def project_node(self, node_id: str) -> PrimeSnapshot:
        """Project the current snapshot for a Prime node."""
        result = await self._request("POST", f"/api/v1/prime/nodes/{node_id}/project")
        data = result.get("data", result)
        return PrimeSnapshot.from_dict(data)

    async def node_field_provenance(
        self,
        node_id: str,
        field: str,
    ) -> Optional[PrimeProvenance]:
        """Get provenance for a single projected field of a Prime node.

        Returns None if no provenance exists for the field (404).
        """
        try:
            result = await self._request(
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

    async def rotate_client_key(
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
        return proto.parse_json(await self._send_signed(request))  # type: ignore[no-any-return]

    async def revoke_own_client_key(self, key: Es256AssertionProvider) -> Dict[str, Any]:
        """Revoke `key` with its own credential and an `AllSource-Key-Proof` header.

        A self-revocation never revokes the key's successors.
        """
        from allsource_client.assertion import revoke_request

        return proto.parse_json(await self._send_signed(revoke_request(key)))  # type: ignore[no-any-return]

    async def _send_signed(self, request: proto.Request) -> httpx.Response:
        # The request carries its own bearer; the client's auth would replace it.
        return await self._http.request(
            request.method,
            request.path,
            json=request.body,
            headers=request.headers,
            auth=None,
        )

    # --- Health ---

    async def health(self) -> Dict[str, Any]:
        """Check API health."""
        return await self._request("GET", "/health")  # type: ignore[no-any-return]


class AsyncQueryClient(AllSourceAsyncClient):
    """`QueryClient` on the async client: traffic through the Query Service or gateway."""


class AsyncCoreClient(AllSourceAsyncClient):
    """`CoreClient` on the async client: straight at Core, one hop."""

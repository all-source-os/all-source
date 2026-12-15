"""Auto-pagination over the `limit`/`offset` list endpoints.

Events are ordered by `(timestamp, version)` and entities by last-event time
with an `entity_id` tie-break, so an ascending walk neither skips nor repeats a
row. A descending walk of a stream still taking writes can shift; prefer
ascending order when paging a live stream.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, AsyncIterator, Dict, Iterator, List, Optional

from allsource_client._listing import PageWalk, query_events_page_kwargs
from allsource_client.models import EntitySummary, ReadId
from allsource_client.types import Event, EventList

if TYPE_CHECKING:
    from allsource_client.async_client import AllSourceAsyncClient
    from allsource_client.client import AllSourceClient


class _Paginator:
    def __init__(self, walk: PageWalk) -> None:
        self._walk = walk

    @property
    def page_size(self) -> int:
        """Items requested per page."""
        return self._walk.page_size

    @property
    def offset(self) -> int:
        """Offset the next page starts at: how many items were consumed so far."""
        return self._walk.offset

    @property
    def is_exhausted(self) -> bool:
        return self._walk.exhausted


def _events_page(walk: PageWalk, result: Any) -> Optional[List[Event]]:
    assert isinstance(result, EventList)
    head = result.events[0].id if result.events else None
    done = result.has_more_reported and not result.has_more
    return result.events if walk.accept(head, len(result.events), done) else None


class EventPaginator(_Paginator):
    """Pages of `query_events`; every page carries one `ReadId`. Iterate for pages."""

    def __init__(
        self,
        client: AllSourceClient,
        filters: Dict[str, Any],
        limit: Optional[int],
        offset: Optional[int],
        read_id: Optional[ReadId],
    ) -> None:
        super().__init__(PageWalk("events", limit, offset))
        self._client = client
        self._filters = filters
        self.read_id = read_id or ReadId()

    def next_page(self) -> Optional[List[Event]]:
        """The next page, or `None` once the results are exhausted."""
        if self._walk.exhausted:
            return None
        kwargs = query_events_page_kwargs(self._filters, self._walk, self.read_id)
        return _events_page(self._walk, self._client.query_events(**kwargs))

    def collect_all(self) -> List[Event]:
        """Every remaining event in one list; holds the whole result set in memory."""
        return [event for page in self for event in page]

    def __iter__(self) -> Iterator[List[Event]]:
        while (page := self.next_page()) is not None:
            yield page


class EntityPaginator(_Paginator):
    """Pages of `list_entities`. Iterate for pages."""

    def __init__(
        self, client: AllSourceClient, filters: Dict[str, Any], limit: Optional[int], offset: Optional[int]
    ) -> None:
        super().__init__(PageWalk("entities", limit, offset))
        self._client = client
        self._filters = filters

    def next_page(self) -> Optional[List[EntitySummary]]:
        """The next page, or `None` once the results are exhausted."""
        if self._walk.exhausted:
            return None
        resp = self._client.list_entities(
            **self._filters, limit=self._walk.page_size, offset=self._walk.start()
        )
        head = resp.entities[0].entity_id if resp.entities else None
        return resp.entities if self._walk.accept(head, len(resp.entities), not resp.has_more) else None

    def collect_all(self) -> List[EntitySummary]:
        return [entity for page in self for entity in page]

    def __iter__(self) -> Iterator[List[EntitySummary]]:
        while (page := self.next_page()) is not None:
            yield page


class AsyncEventPaginator(_Paginator):
    """Async pages of `query_events`; every page carries one `ReadId`."""

    def __init__(
        self,
        client: AllSourceAsyncClient,
        filters: Dict[str, Any],
        limit: Optional[int],
        offset: Optional[int],
        read_id: Optional[ReadId],
    ) -> None:
        super().__init__(PageWalk("events", limit, offset))
        self._client = client
        self._filters = filters
        self.read_id = read_id or ReadId()

    async def next_page(self) -> Optional[List[Event]]:
        if self._walk.exhausted:
            return None
        kwargs = query_events_page_kwargs(self._filters, self._walk, self.read_id)
        return _events_page(self._walk, await self._client.query_events(**kwargs))

    async def collect_all(self) -> List[Event]:
        return [event async for page in self for event in page]

    async def __aiter__(self) -> AsyncIterator[List[Event]]:
        while (page := await self.next_page()) is not None:
            yield page


class AsyncEntityPaginator(_Paginator):
    """Async pages of `list_entities`."""

    def __init__(
        self,
        client: AllSourceAsyncClient,
        filters: Dict[str, Any],
        limit: Optional[int],
        offset: Optional[int],
    ) -> None:
        super().__init__(PageWalk("entities", limit, offset))
        self._client = client
        self._filters = filters

    async def next_page(self) -> Optional[List[EntitySummary]]:
        if self._walk.exhausted:
            return None
        resp = await self._client.list_entities(
            **self._filters, limit=self._walk.page_size, offset=self._walk.start()
        )
        head = resp.entities[0].entity_id if resp.entities else None
        return resp.entities if self._walk.accept(head, len(resp.entities), not resp.has_more) else None

    async def collect_all(self) -> List[EntitySummary]:
        return [entity async for page in self for entity in page]

    async def __aiter__(self) -> AsyncIterator[List[EntitySummary]]:
        while (page := await self.next_page()) is not None:
            yield page

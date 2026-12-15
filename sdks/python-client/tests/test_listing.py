"""Entity listing, paginators, replays, consumers, streams, attribution and event-type normalization."""

import gzip
import json
import re
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Dict, List

import pytest
from pytest_httpx import HTTPXMock

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    CoreClient,
    EventList,
    NotModified,
    ProtocolError,
    QueryClient,
    ReadId,
    normalize_event_type,
)

BASE_URL = "http://localhost:3902"
QUERY_PATH = "/api/v1/events/query"


@pytest.fixture
def client() -> AllSourceClient:
    return AllSourceClient(api_key="test-key", base_url=BASE_URL)


@pytest.fixture
def async_client() -> AllSourceAsyncClient:
    return AllSourceAsyncClient(api_key="test-key", base_url=BASE_URL)


def event_json(id: str) -> Dict[str, Any]:
    return {
        "id": id,
        "event_type": "auth.org.created",
        "entity_id": id,
        "payload": {},
        "timestamp": "2026-01-01T00:00:00Z",
        "version": 1,
        "tenant_id": "default",
    }


def entity_json(id: str) -> Dict[str, Any]:
    return {
        "entity_id": id,
        "event_count": 1,
        "last_event_type": "auth.org.created",
        "last_event_at": "2026-01-01T00:00:00Z",
    }


def url(path: str) -> "re.Pattern[str]":
    return re.compile(re.escape(BASE_URL + path) + r"(\?.*)?$")


class TestEntities:
    def test_list_entities_sends_filters_and_decodes(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            json={"entities": [entity_json("org-a")], "total": 7, "has_more": True}
        )

        resp = client.list_entities(event_type_prefix="auth.org.", limit=1, offset=2, order="asc")

        assert resp.total == 7 and resp.has_more
        assert resp.entities[0].entity_id == "org-a"
        assert resp.entities[0].last_event_type == "auth.org.created"
        request = httpx_mock.get_request()
        assert request is not None
        assert request.url.path == "/api/v1/entities"
        assert dict(request.url.params) == {
            "event_type_prefix": "auth.org.",
            "limit": "1",
            "offset": "2",
            "order": "asc",
        }

    def test_list_entities_refuses_an_unknown_order(self, client: AllSourceClient) -> None:
        with pytest.raises(ValueError):
            client.list_entities(order="sideways")

    def test_detect_duplicates(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            json={
                "duplicates": [{"key": {"email": "a@x"}, "entity_ids": ["u1", "u2"], "count": 2}],
                "total": 1,
                "has_more": False,
            }
        )

        resp = client.detect_duplicates("user.", "email", limit=10)

        assert resp.duplicates[0].entity_ids == ["u1", "u2"]
        assert resp.duplicates[0].key == {"email": "a@x"}
        request = httpx_mock.get_request()
        assert request is not None
        assert request.url.path == "/api/v1/entities/duplicates"
        assert dict(request.url.params) == {
            "event_type_prefix": "user.",
            "group_by": "email",
            "limit": "10",
        }


class TestPaginators:
    def test_event_paginator_walks_every_page(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=2&offset=0",
            json={"events": [event_json("e1"), event_json("e2")], "count": 2, "total_count": 3, "has_more": True},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=2&offset=2",
            json={"events": [event_json("e3")], "count": 1, "total_count": 3, "has_more": False},
        )

        events = client.query_events_paged(limit=2).collect_all()

        assert [e.id for e in events] == ["e1", "e2", "e3"]

    def test_event_paginator_stops_on_a_short_page_when_has_more_is_absent(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"events": [event_json("e1")], "count": 1})

        pages = client.query_events_paged(limit=10)

        first = pages.next_page()
        assert first is not None and len(first) == 1
        assert pages.next_page() is None
        assert pages.is_exhausted

    def test_a_full_page_without_has_more_asks_for_the_next(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=1&offset=0", json={"events": [event_json("e1")], "count": 1}
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=1&offset=1", json={"events": [], "count": 0}
        )

        assert [e.id for e in client.query_events_paged(limit=1).collect_all()] == ["e1"]

    def test_a_server_that_drops_offset_is_a_protocol_error_not_a_loop(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            json={"events": [event_json("e1"), event_json("e2")], "count": 2, "has_more": True},
            is_reusable=True,
        )

        pages = client.query_events_paged(limit=2)
        assert pages.next_page() is not None
        with pytest.raises(ProtocolError, match="offset=2"):
            pages.next_page()
        assert pages.is_exhausted

    def test_event_paginator_sends_one_read_id_on_every_page(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?event_type_prefix=auth.&limit=1&offset=0",
            json={"events": [event_json("e1")], "count": 1, "has_more": True},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?event_type_prefix=auth.&limit=1&offset=1",
            json={"events": [], "count": 0, "has_more": False},
        )

        pages = client.query_events_paged(limit=1, event_type_prefix="auth.")
        pages.collect_all()

        ids = {r.headers["X-Allsource-Read-Id"] for r in httpx_mock.get_requests()}
        assert ids == {str(pages.read_id)}
        assert re.fullmatch(r"[0-9a-f]{16}", str(pages.read_id))
        assert all("read_id" not in r.url.params for r in httpx_mock.get_requests())

    def test_two_walks_get_two_read_ids(self, client: AllSourceClient) -> None:
        assert client.query_events_paged().read_id != client.query_events_paged().read_id

    def test_entity_paginator_walks_every_page(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/entities?limit=2&offset=0",
            json={"entities": [entity_json("org-a"), entity_json("org-b")], "total": 3, "has_more": True},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/entities?limit=2&offset=2",
            json={"entities": [entity_json("org-c")], "total": 3, "has_more": False},
        )

        pages = list(client.list_entities_paged(limit=2))

        assert [[e.entity_id for e in page] for page in pages] == [["org-a", "org-b"], ["org-c"]]

    def test_paginator_honors_the_starting_offset(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/entities?limit=10&offset=5",
            json={"entities": [entity_json("org-f")], "total": 6, "has_more": False},
        )

        pages = client.list_entities_paged(limit=10, offset=5)
        assert pages.offset == 5
        page = pages.next_page()
        assert page is not None and page[0].entity_id == "org-f"
        assert pages.offset == 6

    async def test_async_paginators(
        self, async_client: AllSourceAsyncClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=2&offset=0",
            json={"events": [event_json("e1"), event_json("e2")], "count": 2, "has_more": True},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}{QUERY_PATH}?limit=2&offset=2",
            json={"events": [event_json("e3")], "count": 1, "has_more": False},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/entities?event_type_prefix=auth.&limit=100&offset=0",
            json={"entities": [entity_json("org-a")], "total": 1, "has_more": False},
        )

        events = await async_client.query_events_paged(limit=2).collect_all()
        pages = [page async for page in async_client.list_entities_paged(event_type_prefix="auth.")]

        assert [e.id for e in events] == ["e1", "e2", "e3"]
        assert [e.entity_id for e in pages[0]] == ["org-a"]
        await async_client.close()


REPLAY_RUN = {
    "replay_id": "replay-1",
    "projection_name": "customer_ltv",
    "status": "running",
    "started_at": "2026-12-01T00:00:00Z",
    "updated_at": "2026-12-01T00:00:01Z",
    "completed_at": None,
    "total_events": 10,
    "processed_events": 4,
    "failed_events": 0,
    "progress_percentage": 40.0,
    "events_per_second": 120.5,
    "error_message": None,
}


class TestProjectionsAndReplays:
    def test_list_projections(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            json={"projections": [{"name": "entity_snapshots", "state": {"n": 1}, "kind": "builtin"}], "total": 1}
        )

        resp = client.list_projections()

        assert resp.total == 1
        assert resp.projections[0].name == "entity_snapshots"
        assert resp.projections[0].extra == {"kind": "builtin"}

    def test_replay_workflow_uses_tenant_scoped_routes(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        analysis = {
            "projection_name": "customer_ltv",
            "projection_title": "Customer LTV",
            "projection_kind": "aggregate",
            "projection_status": "enabled",
            "current_entity_count": 3,
            "total_events": 10,
            "sampled_events": 10,
            "analysis_scope": "full",
            "event_type_distribution": [{"event_type": "order.placed", "count": 10, "share": 1.0}],
            "sampled_entity_count": 1,
            "sampled_entities": [{"entity_id": "c-1", "event_count": 10}],
            "first_event_at": None,
            "last_event_at": "2026-12-01T00:00:00Z",
            "analyzed_at": "2026-12-01T00:00:00Z",
            "ready_to_replay": True,
            "checks": [{"key": "tenant", "label": "Tenant scoped", "status": "pass", "detail": "ok"}],
            "warnings": [],
        }
        httpx_mock.add_response(url=f"{BASE_URL}/api/replay/preview", method="POST", json={"data": analysis})
        httpx_mock.add_response(url=f"{BASE_URL}/api/replay", method="POST", json={"data": REPLAY_RUN})
        httpx_mock.add_response(url=f"{BASE_URL}/api/replay", method="GET", json={"data": [REPLAY_RUN]})
        httpx_mock.add_response(url=f"{BASE_URL}/api/replay/replay-1", method="GET", json={"data": REPLAY_RUN})
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/replay/replay-1/cancel",
            method="POST",
            json={"data": {**REPLAY_RUN, "status": "cancelled"}},
        )

        preview = client.analyze_projection_replay("customer_ltv")
        started = client.start_projection_replay("customer_ltv")
        runs = client.list_projection_replays()
        one = client.get_projection_replay("replay-1")
        cancelled = client.cancel_projection_replay("replay-1")

        assert preview.ready_to_replay and preview.event_type_distribution[0].share == 1.0
        assert preview.checks[0].status == "pass"
        assert started.replay_id == "replay-1" and started.events_per_second == 120.5
        assert [r.replay_id for r in runs] == ["replay-1"]
        assert one.progress_percentage == 40.0
        assert cancelled.status == "cancelled"
        bodies = [json.loads(r.content) for r in httpx_mock.get_requests() if r.method == "POST"]
        assert bodies == [{"projection_name": "customer_ltv"}, {"projection_name": "customer_ltv"}, {}]

    async def test_async_replay_start(
        self, async_client: AllSourceAsyncClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(url=f"{BASE_URL}/api/replay", method="POST", json={"data": REPLAY_RUN})

        run = await async_client.start_projection_replay("customer_ltv")

        assert run.status == "running"
        await async_client.close()


CONSUMER_EVENT = {
    "position": 1,
    "id": "11111111-1111-4111-8111-111111111111",
    "event_type": "user.created",
    "entity_id": "user-1",
    "tenant_id": "default",
    "payload": {"name": "Ada"},
    "metadata": None,
    "timestamp": "2026-01-01T00:00:00Z",
    "version": 1,
}


class TestConsumers:
    def test_poll_consumer_events_decodes_flattened_events(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/consumers/w1/events?limit=2",
            json={"events": [CONSUMER_EVENT], "count": 1},
        )

        events = client.poll_consumer_events("w1", 2)

        assert events[0].position == 1
        assert events[0].event.event_type == "user.created"
        assert events[0].event.entity_id == "user-1"

    def test_poll_omits_limit_when_unset(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(url=f"{BASE_URL}/api/v1/consumers/w1/events", json={"events": [], "count": 0})

        assert client.poll_consumer_events("w1") == []

    def test_register_ack_save_and_load(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/consumers",
            method="POST",
            json={"consumer_id": "w1", "event_type_filters": ["asset.*"], "cursor_position": None},
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/consumers/w1/ack", method="POST", json={"status": "ok"}, is_reusable=True
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/consumers/w1",
            json={"consumer_id": "w1", "event_type_filters": [], "cursor_position": 57},
        )

        state = client.register_consumer("w1", ["asset.*"])
        client.ack_consumer("w1", 42)
        client.save_checkpoint("w1", 100)
        position = client.load_checkpoint("w1")

        assert state.consumer_id == "w1" and state.cursor_position is None
        assert position == 57
        posts = [json.loads(r.content) for r in httpx_mock.get_requests() if r.method == "POST"]
        assert posts == [
            {"consumer_id": "w1", "event_type_filters": ["asset.*"]},
            {"position": 42},
            {"position": 100},
        ]

    def test_consumer_ids_are_one_path_segment(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(json={"consumer_id": "skill:abc", "cursor_position": 3})

        client.get_consumer("skill:a/b")

        request = httpx_mock.get_request()
        assert request is not None
        assert request.url.raw_path == b"/api/v1/consumers/skill%3Aa%2Fb"

    async def test_async_load_checkpoint(
        self, async_client: AllSourceAsyncClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"consumer_id": "w1", "cursor_position": 9})

        assert await async_client.load_checkpoint("w1") == 9
        await async_client.close()


class TestStreams:
    def test_with_bytes_sends_the_flag_sort_limit_and_offset(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            json={
                "streams": [
                    {
                        "stream_id": "order-1",
                        "event_count": 2,
                        "last_event_at": "2026-11-01T00:00:00Z",
                        "estimated_bytes": 4096,
                        "events_last_7d": 2,
                    }
                ],
                "total": 9,
                "complete": True,
            }
        )

        listed = client.list_streams(with_bytes=True, sort="bytes", limit=20, offset=40)

        request = httpx_mock.get_request()
        assert request is not None
        assert dict(request.url.params) == {"with_bytes": "true", "sort": "bytes", "limit": "20", "offset": "40"}
        assert listed.total == 9 and listed.complete and listed.incomplete is None
        assert listed.streams[0].estimated_bytes == 4096

    def test_plain_listing_sends_no_params(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(json={"streams": [], "total": 0, "complete": True})

        listed = client.list_streams()

        request = httpx_mock.get_request()
        assert request is not None and dict(request.url.params) == {}
        assert listed.complete

    @pytest.mark.parametrize(
        "body,with_bytes,reason",
        [
            ({"streams": [], "total": 0, "complete": False}, True, "scan_interrupted"),
            ({"streams": [], "total": 0}, True, "bytes_unavailable"),
            (
                {"streams": [{"stream_id": "s", "event_count": 1, "events_last_7d": 1}], "total": 1, "complete": True},
                True,
                "bytes_unavailable",
            ),
            (
                {"streams": [{"stream_id": "s", "event_count": 1, "estimated_bytes": 9}], "total": 1, "complete": True},
                True,
                "bytes_unavailable",
            ),
            ({"streams": [], "total": 0, "complete": False, "reason": "no_tenant"}, False, "no_tenant"),
            ({"streams": [], "total": 0}, False, "completeness_unknown"),
        ],
    )
    def test_incomplete_reasons(
        self,
        client: AllSourceClient,
        httpx_mock: HTTPXMock,
        body: Dict[str, Any],
        with_bytes: bool,
        reason: str,
    ) -> None:
        httpx_mock.add_response(json=body)

        listed = client.list_streams(with_bytes=with_bytes)

        assert not listed.complete
        assert listed.incomplete == reason

    def test_tenant_stats_decodes_census_and_range(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/stats",
            json={
                "event_types": {"order.placed": 3, "user.created": 2},
                "oldest_event": "2026-10-01T00:00:00Z",
                "newest_event": "2026-11-01T00:00:00Z",
            },
        )

        stats = client.tenant_stats()

        assert stats.event_types == {"order.placed": 3, "user.created": 2}
        assert stats.oldest == "2026-10-01T00:00:00Z"
        assert stats.newest == "2026-11-01T00:00:00Z"

    def test_tenant_stats_without_a_census_is_an_error_not_an_empty_census(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"total_events": 5})

        with pytest.raises(ProtocolError):
            client.tenant_stats()

    async def test_async_list_streams(
        self, async_client: AllSourceAsyncClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"streams": [], "total": 0, "complete": True})
        httpx_mock.add_response(json={"event_types": {}})

        assert (await async_client.list_streams()).complete
        assert (await async_client.tenant_stats()).event_types == {}
        await async_client.close()


class TestAttribution:
    def test_default_caller_is_sent_on_every_request(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(json={"events": [], "count": 0}, is_reusable=True)
        client = AllSourceClient(api_key="k", base_url=BASE_URL, caller="billing.sync")

        client.query_events()
        client.list_entities()
        client.health()

        assert {r.headers["X-Allsource-Caller"] for r in httpx_mock.get_requests()} == {"billing.sync"}

    def test_per_request_caller_overrides_the_default(self, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(json={"events": [], "count": 0})
        client = AllSourceClient(api_key="k", base_url=BASE_URL, caller="billing.sync")

        client.query_events(caller="billing.report")

        request = httpx_mock.get_request()
        assert request is not None
        assert request.headers.get_list("X-Allsource-Caller") == ["billing.report"]

    @pytest.mark.parametrize("caller", ["Billing", "1x", "unattributed", "other", "invalid", "a" * 65])
    def test_a_caller_the_server_would_count_as_invalid_is_refused_before_sending(
        self, client: AllSourceClient, caller: str
    ) -> None:
        with pytest.raises(ValueError):
            client.query_events(caller=caller)
        with pytest.raises(ValueError):
            AllSourceClient(api_key="k", base_url=BASE_URL, caller=caller)

    def test_attribution_travels_as_headers_never_as_query_parameters(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"events": [], "count": 0})
        read_id = ReadId()

        client.query_events(caller="ops.tool", read_id=read_id, entity_id="e-1")

        request = httpx_mock.get_request()
        assert request is not None
        assert dict(request.url.params) == {"entity_id": "e-1"}
        assert request.headers["X-Allsource-Read-Id"] == str(read_id)
        assert request.headers["X-Allsource-Caller"] == "ops.tool"

    def test_read_id_is_sixteen_lowercase_hex_characters(self) -> None:
        assert re.fullmatch(r"[0-9a-f]{16}", str(ReadId()))
        assert ReadId.parse("0123456789abcdef") == ReadId("0123456789abcdef")
        for bad in ("0123456789ABCDEF", "0123", "0123456789abcdeg"):
            assert ReadId.parse(bad) is None
            with pytest.raises(ValueError):
                ReadId(bad)

    def test_response_meta_carries_etag_rate_limit_and_body_bytes(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        body = b'{"events":[],"count":0}'
        httpx_mock.add_response(
            content=body,
            headers={
                "ETag": 'W/"abc"',
                "RateLimit": "limit=100, remaining=99, reset=30",
                "RateLimit-Policy": "100;w=60",
                "Content-Type": "application/json",
            },
        )

        result = client.query_events()

        assert isinstance(result, EventList) and result.meta is not None
        assert result.meta.etag == 'W/"abc"' == result.etag
        assert result.meta.rate_limit == "limit=100, remaining=99, reset=30"
        assert result.meta.rate_limit_policy == "100;w=60"
        assert result.meta.body_bytes == len(body)

    def test_a_304_carries_its_own_headers(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(status_code=304, headers={"ETag": '"v1"', "RateLimit": "remaining=5"})

        result = client.query_events(if_none_match='"v1"')

        assert result == NotModified(etag='"v1"')
        assert isinstance(result, NotModified) and result.meta is not None
        assert result.meta.rate_limit == "remaining=5" and result.meta.body_bytes is None

    def test_gzip_is_negotiated_and_decoded(self) -> None:
        raw = json.dumps({"events": [event_json("e1")], "count": 1}).encode()
        seen: List[str] = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                seen.append(self.headers.get("Accept-Encoding", ""))
                body = gzip.compress(raw)
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Encoding", "gzip")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args: Any) -> None:
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with AllSourceClient(api_key="k", base_url=base) as client:
                result = client.query_events()
        finally:
            server.shutdown()
            server.server_close()

        assert "gzip" in seen[0]
        assert isinstance(result, EventList) and result.events[0].id == "e1"
        assert result.meta is not None and result.meta.body_bytes == len(raw)


class TestNormalize:
    @pytest.mark.parametrize(
        "given,expected",
        [
            ("VerificationCreated", "verification.created"),
            ("TwoFactorCreated", "two.factor.created"),
            ("ApiKeyDeleted", "api.key.deleted"),
            ("userCreated", "user.created"),
            ("user_created", "user.created"),
            ("USER_CREATED", "user.created"),
            ("user-created", "user.created"),
            ("auth.user.created", "auth.user.created"),
            ("Auth.User.Created", "auth.user.created"),
            ("APIKeyCreated", "api.key.created"),
            ("HTTPRequestSent", "http.request.sent"),
            ("Created", "created"),
        ],
    )
    def test_normalize_event_type(self, given: str, expected: str) -> None:
        assert normalize_event_type(given) == expected

    def test_ingest_and_batch_normalize_event_types(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/events", method="POST", json={"event_id": "e1", "timestamp": "t"}
        )
        httpx_mock.add_response(
            url=f"{BASE_URL}/api/v1/events/batch",
            method="POST",
            json={"total": 1, "ingested": 1, "events": [{"event_id": "e2", "timestamp": "t"}]},
        )
        batch: List[Dict[str, Any]] = [{"event_type": "OrderPlaced", "entity_id": "o1", "payload": {}}]

        single = client.ingest("UserCreated", "u1", {})
        many = client.ingest_batch(batch)

        bodies = [json.loads(r.content) for r in httpx_mock.get_requests()]
        assert bodies[0]["event_type"] == "user.created" and single.event_type == "user.created"
        assert bodies[1]["events"][0]["event_type"] == "order.placed"
        assert many[0].event_type == "order.placed"
        assert batch[0]["event_type"] == "OrderPlaced", "the caller's dicts are not mutated"


class TestSurface:
    def test_view_entities_is_public(self, client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
        httpx_mock.add_response(
            json={"rows": [{"key": "k1", "state": {"n": 1}, "version": 2}], "next": "k1", "revision": 5, "generation": 1}
        )

        page = client.view_entities("ops_status", prefix="k", limit=1)

        assert page.rows[0].key == "k1" and page.next == "k1"
        request = httpx_mock.get_request()
        assert request is not None
        assert request.url.path == "/api/v1/views/ops_status/entities"
        assert dict(request.url.params) == {"prefix": "k", "limit": "1"}

    def test_get_entity_events_and_get_events_by_type(
        self, client: AllSourceClient, httpx_mock: HTTPXMock
    ) -> None:
        httpx_mock.add_response(json={"events": [], "count": 0}, is_reusable=True)

        client.get_entity_events("e-1")
        client.get_events_by_type("order.placed")

        params = [dict(r.url.params) for r in httpx_mock.get_requests()]
        assert params == [{"entity_id": "e-1"}, {"event_type": "order.placed"}]

    def test_core_and_query_clients_are_full_clients(self) -> None:
        core = CoreClient(api_key="k", base_url="http://localhost:3900/")
        query = QueryClient(api_key="k", base_url="http://localhost:3902")
        assert isinstance(core, AllSourceClient) and isinstance(query, AllSourceClient)
        assert core._base_url == "http://localhost:3900"
        assert callable(core.register_consumer) and callable(query.list_entities)

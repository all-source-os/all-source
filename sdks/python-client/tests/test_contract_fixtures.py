"""Every fixture in sdks/contract/fixtures: `queue_*` through both clients, the rest through the sync client."""

import asyncio
import inspect
import json
from pathlib import Path
from typing import Any, Callable, Dict, List

import pytest
from pytest_httpx import HTTPXMock

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    CircuitState,
    EntityState,
    EpochChangedError,
    EventList,
    FeedCursor,
    InvalidViewError,
    NotModified,
    ReadModelCommit,
    SearchCapacityError,
    SignatureRequest,
    SigningError,
    SyncCheckpoint,
    SyncDelete,
    SyncUpsert,
    VersionConflictError,
    ViewLatest,
    ViewNotFound,
    ViewResetError,
)
from tests.contract import assert_request, fixture_names, load, respond
from tests.queue_drivers import QUEUE_DRIVERS
from tests.queue_harness import Script, Harness

BASE_URL = "http://localhost:3902"

Driver = Callable[[AllSourceClient, HTTPXMock, Dict[str, Any]], None]


def _only_request(httpx_mock: HTTPXMock, fixture: Dict[str, Any]) -> None:
    requests = httpx_mock.get_requests()
    assert len(requests) == 1
    assert_request(requests[0], fixture)


def entity_state(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    state = client.entity_state("skill:abc")
    assert isinstance(state, EntityState)
    assert state.current_state == {"name": "x", "status": "published"}
    assert state.version == 12
    assert state.event_count == 12
    assert state.history is None
    assert state.etag == fx["response"]["headers"]["ETag"]
    _only_request(httpx_mock, fx)


def entity_state_not_modified(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    tag = fx["request"]["headers"]["If-None-Match"]
    assert client.entity_state("skill:abc", if_none_match=tag) == NotModified(etag=tag)
    _only_request(httpx_mock, fx)


def event_feed(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    page = client.feed(cursor=FeedCursor(epoch=41, position=0), prefixes=["skill."], limit=100)
    assert page.next_cursor == FeedCursor(epoch=41, position=1)
    assert page.head == FeedCursor(epoch=41, position=3)
    assert page.caught_up is True
    assert [e.event_type for e in page.events] == ["skill.published"]
    _only_request(httpx_mock, fx)


def event_feed_epoch_changed(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    with pytest.raises(EpochChangedError) as err:
        client.feed(cursor=FeedCursor(epoch=40, position=17))
    assert err.value.expected_version == 40
    assert err.value.current_version == 41
    _only_request(httpx_mock, fx)


def events_query_with_entity_version(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    result = client.query_events(entity_id="skill:abc", limit=1)
    assert isinstance(result, EventList)
    assert result.entity_version == 12
    assert result.total_count == 12
    assert result.has_more is True
    assert result.etag == fx["response"]["headers"]["ETag"]
    assert result.events[0].payload == {"name": "x"}
    _only_request(httpx_mock, fx)


def entity_state_as_of_valid(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    state = client.entity_state("skill:abc", as_of_valid="2026-09-15T00:00:00Z")
    assert isinstance(state, EntityState)
    assert state.as_of_valid == "2026-09-15T00:00:00Z"
    assert state.as_of is None
    assert state.version == 3
    assert state.etag == fx["response"]["headers"]["ETag"]
    _only_request(httpx_mock, fx)


def events_query_valid_time(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    result = client.query_events(
        entity_id="skill:abc",
        as_of_valid="2026-09-15T00:00:00Z",
        since_valid="2026-09-01T00:00:00Z",
        limit=1,
    )
    assert isinstance(result, EventList)
    assert result.events[0].valid_from == "2026-09-05T00:00:00Z"
    assert result.events[0].valid_to is None
    assert result.entity_version == 3
    assert result.etag == fx["response"]["headers"]["ETag"]
    _only_request(httpx_mock, fx)


def rate_limited_retry_after(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    sleeps: List[float] = []
    client._sleep = sleeps.append
    respond(httpx_mock, fx)
    respond(httpx_mock, load("view_changes"))
    items = list(client.sync("ops_status", checkpoint=61, wait=0, follow=False))
    assert sleeps == [1.0]
    assert items[-1] == SyncCheckpoint(revision=62, generation=2)
    requests = httpx_mock.get_requests()
    assert len(requests) == 2
    assert_request(requests[0], fx)
    assert_request(requests[1], fx)


def read_model_commit(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    revision = client.read_model("skills").commit(
        ReadModelCommit(
            expected_revision=7,
            checkpoint=FeedCursor(epoch=41, position=3),
            changes={"skill:abc": {"status": "retired"}, "skill:old": None},
        )
    )
    assert revision == 8
    _only_request(httpx_mock, fx)


def read_model_commit_conflict(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    with pytest.raises(VersionConflictError) as err:
        client.read_model("skills").commit(
            ReadModelCommit(
                expected_revision=6,
                checkpoint=FeedCursor(epoch=41, position=3),
                changes={"skill:abc": {"status": "retired"}},
            )
        )
    assert not isinstance(err.value, EpochChangedError)
    assert err.value.current_version == 7
    _only_request(httpx_mock, fx)


def read_model_page(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    page = client.read_model("skills").page(prefix="skill:", limit=100)
    assert page.rows == {"skill:abc": {"status": "published"}}
    assert page.content_revision == 7
    assert page.checkpoint == FeedCursor(epoch=41, position=3)
    assert page.next is None
    assert page.unchanged is False
    _only_request(httpx_mock, fx)


def read_model_unchanged(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    page = client.read_model("skills").page(prefix="skill:", revision=7)
    assert page.unchanged is True
    assert page.rows == {}
    _only_request(httpx_mock, fx)


def view_changes(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    items = list(client.sync("ops_status", checkpoint=61, wait=0, follow=False))
    assert items == [
        SyncUpsert(key="probe-a:2026-10-27", state={"ok": 1431, "failed": 2}, version=62),
        SyncDelete(key="probe-z:2026-10-20", version=62),
        SyncCheckpoint(revision=62, generation=2),
    ]
    _only_request(httpx_mock, fx)


def view_changes_empty_after_wait(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    assert list(client.sync("ops_status", checkpoint=62, wait=20, follow=False)) == []
    _only_request(httpx_mock, fx)


def view_changes_reset(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    with pytest.raises(ViewResetError) as err:
        client.view_changes("ops_status", after=12)
    assert err.value.generation == 3
    _only_request(httpx_mock, fx)


def view_define(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    info = client.define_view("ops_status", fx["request"]["body"])
    assert info.generation == 1
    assert info.ready is False
    assert info.checkpoint is None
    assert info.definition == fx["request"]["body"]
    _only_request(httpx_mock, fx)


def view_define_invalid(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    with pytest.raises(InvalidViewError) as err:
        client.define_view("ops_status", fx["request"]["body"])
    assert err.value.detail == "ops must contain 1..64 operations"
    assert err.value.status_code == 400
    _only_request(httpx_mock, fx)


def _latest_many_two_pages(client: AllSourceClient, httpx_mock: HTTPXMock) -> None:
    respond(httpx_mock, load("view_entities_page_1"))
    respond(httpx_mock, load("view_entities_page_2"))
    rows = list(client.latest_many("ops_status", limit=2))
    assert [row.key for row in rows] == [
        "probe-a:2026-10-26",
        "probe-a:2026-10-27",
        "probe-z:2026-10-20",
    ]
    assert rows[2].state == {"ok": 12, "failed": 9}


def view_entities_page_1(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    _latest_many_two_pages(client, httpx_mock)
    assert_request(httpx_mock.get_requests()[0], fx)


def view_entities_page_2(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    _latest_many_two_pages(client, httpx_mock)
    assert_request(httpx_mock.get_requests()[1], fx)


def view_get(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    info = client.get_view("ops_status")
    assert info.generation == 2
    assert info.revision == 62
    assert info.checkpoint == FeedCursor(epoch=41, position=9120)
    assert info.ready is True
    _only_request(httpx_mock, fx)


def view_latest(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    row = client.latest("ops_status", "probe-a:2026-10-27")
    assert isinstance(row, ViewLatest)
    assert row.state == {"ok": 1430, "failed": 2}
    assert row.version == 57
    assert row.etag == fx["response"]["headers"]["ETag"]
    _only_request(httpx_mock, fx)


def view_latest_not_found(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    result = client.latest("ops_status", "probe-q:2026-10-27")
    assert result == ViewNotFound(view="ops_status", key="probe-q:2026-10-27", ready=True)
    _only_request(httpx_mock, fx)


def view_latest_not_modified(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    respond(httpx_mock, fx)
    tag = fx["request"]["headers"]["If-None-Match"]
    result = client.latest("ops_status", "probe-a:2026-10-27", if_none_match=tag)
    assert result == NotModified(etag=tag)
    _only_request(httpx_mock, fx)


def views_list(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    views = client.list_views()
    assert [(v.view, v.generation, v.ready) for v in views] == [
        ("ops_status", 2, True),
        ("skill_catalog", 1, False),
    ]
    _only_request(httpx_mock, fx)


HYBRID = dict(
    query="invoice overdue",
    limit=5,
    event_type="note.created",
    semantic_weight=0.7,
    keyword_weight=0.3,
)
SEMANTIC = dict(query="late payment", limit=3, event_type="note.created", min_similarity=0.5)
NOTE_41 = {"title": "Invoice 1042 overdue", "body": "Chase the client on Friday."}


def search_hybrid(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    result = client.search_hybrid(**HYBRID)  # type: ignore[arg-type]
    assert result.partial is False
    assert result.mode == "keyword"
    assert [(h.event_id, h.entity_id, h.keyword_score) for h in result.hits] == [
        ("0193b7a2-4c1e-7d3a-9f10-2b6c8e4a1d01", "note:41", 0.91),
        ("0193b7a2-4c1e-7d3a-9f10-2b6c8e4a1d02", "note:17", 0.4),
    ]
    assert result.hits[0].semantic_score is None
    assert result.hits[0].payload == NOTE_41
    _only_request(httpx_mock, fx)


def search_semantic(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    result = client.search_semantic(**SEMANTIC)  # type: ignore[arg-type]
    assert result.partial is True
    assert result.mode is None
    assert len(result.hits) == 1
    hit = result.hits[0]
    assert (hit.score, hit.event_type, hit.timestamp) == (0.83, "note.created", "2026-12-01T09:30:00Z")
    assert hit.semantic_score is None and hit.keyword_score is None
    assert hit.payload == NOTE_41
    _only_request(httpx_mock, fx)


def search_index_building(
    client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]
) -> None:
    sleeps: List[float] = []
    client._sleep = sleeps.append
    client._policy.breaker._threshold = 1
    respond(httpx_mock, fx)
    answer = load("search_hybrid")
    respond(httpx_mock, answer)
    result = client.search_hybrid(**HYBRID)  # type: ignore[arg-type]
    assert sleeps == [2.0]
    assert len(result.hits) == 2
    assert client.circuit_state() is CircuitState.CLOSED
    requests = httpx_mock.get_requests()
    assert len(requests) == 2
    assert_request(requests[0], fx)
    assert_request(requests[1], answer)


def search_capacity(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    client._sleep = lambda _: pytest.fail("search_capacity must not be retried")
    client._policy.breaker._threshold = 1
    respond(httpx_mock, fx)
    with pytest.raises(SearchCapacityError) as err:
        client.search_semantic(**SEMANTIC)  # type: ignore[arg-type]
    assert err.value.code == "search_capacity"
    assert str(err.value) == "search capacity is full; no new tenant can be indexed"
    assert err.value.status_code == 503
    assert client.circuit_state() is CircuitState.CLOSED
    _only_request(httpx_mock, fx)



_VECTOR = json.loads(
    (Path(__file__).resolve().parents[3] / "apps/core/tests/fixtures/signing/longhand_skill_vector.json").read_text()
)
REQUEST_ID = "5f1c2a9e-3b7d-4c11-9a0e-6d2f8b4c1e70"
DIGEST = _VECTOR["payload_sha256"]
PAYLOAD = _VECTOR["payload"].encode()
SIGNATURE = _VECTOR["signature_base64"]
FILE = {
    "key_alias": "longhand-skills",
    "payload_digest": DIGEST,
    "payload_size": len(PAYLOAD),
    "purpose": "longhand.skill.publish",
    "subject": "pr-summary@1.2.0",
    "on_behalf_of": {"subject": "user-7", "kind": "agent"},
    "client_request_id": f"longhand.skill.publish:pr-summary@1.2.0:{DIGEST}",
}
APPROVER = {"subject": "user-admin-1", "display": "admin@longhand.example", "session_kind": "human"}


def _approve(client: AllSourceClient) -> SignatureRequest:
    return client.approve_signature_request(REQUEST_ID, payload_digest=DIGEST, payload=PAYLOAD, **APPROVER)


def signing_file(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    filed = client.file_signature_request(**FILE)  # type: ignore[arg-type]
    assert filed.created is True
    assert (filed.request.state, filed.request.request_id) == ("pending", REQUEST_ID)
    _only_request(httpx_mock, fx)


def signing_file_idempotent(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    filed = client.file_signature_request(**FILE)  # type: ignore[arg-type]
    assert filed.created is False
    assert filed.request.request_id == REQUEST_ID
    _only_request(httpx_mock, fx)


def signing_get_issued(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    request = client.get_signature_request(REQUEST_ID)
    assert (request.state, request.signature) == ("issued", SIGNATURE)
    assert [h["type"] for h in request.history] == ["requested", "issued"]
    _only_request(httpx_mock, fx)


def signing_list(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    page = client.list_signature_requests(state="pending", purpose="longhand.skill.publish", limit=2)
    assert len(page.requests) == 2
    assert page.next == "MjAyNi0xMi0xNlQxMjowMDowMCswMDowMHw4YTJkNGY2MS0wYzNlLTRiOWEtYjdkNS0xOWUzYzZhMGY4NDI"
    _only_request(httpx_mock, fx)


def signing_approve(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    request = _approve(client)
    assert (request.state, request.signature) == ("issued", SIGNATURE)
    assert request.approver is not None and request.approver["session_kind"] == "human"
    _only_request(httpx_mock, fx)


def signing_reject(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    request = client.reject_signature_request(
        REQUEST_ID, payload_digest=DIGEST, reason="wrong version", **APPROVER
    )
    assert (request.state, request.reason) == ("rejected", "wrong version")
    _only_request(httpx_mock, fx)


def signing_cancel(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    assert client.cancel_signature_request(REQUEST_ID).state == "cancelled"
    _only_request(httpx_mock, fx)


def signing_key_get(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    key = client.get_signing_key("longhand-skills")
    assert (key.origin, key.public_key) == ("imported", "jJNlBvUdH2EUhjocuEqp7JiMyGS9t5sQxWLcJ2qwmSg=")
    _only_request(httpx_mock, fx)


def signing_keys_list(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    respond(httpx_mock, fx)
    assert [k.alias for k in client.list_signing_keys()] == ["longhand-skills"]
    _only_request(httpx_mock, fx)


def _signing_refusal(code: str) -> Driver:
    def run(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
        client._sleep = lambda _: pytest.fail(f"{code} must not be retried")
        client._policy.breaker._threshold = 1
        respond(httpx_mock, fx)
        with pytest.raises(SigningError) as err:
            _approve(client)
        assert err.value.code == code
        assert client.circuit_state() is CircuitState.CLOSED
        _only_request(httpx_mock, fx)

    return run


def signing_pending_limit(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    client._sleep = lambda _: pytest.fail("signing_pending_limit must not be retried")
    respond(httpx_mock, fx)
    with pytest.raises(SigningError) as err:
        client.file_signature_request(**FILE)  # type: ignore[arg-type]
    assert err.value.code == "signing_pending_limit"
    _only_request(httpx_mock, fx)


def signing_rate_limited(client: AllSourceClient, httpx_mock: HTTPXMock, fx: Dict[str, Any]) -> None:
    sleeps: List[float] = []
    client._sleep = sleeps.append
    for exchange in fx["exchanges"]:
        respond(httpx_mock, exchange)
    filed = client.file_signature_request(**FILE)  # type: ignore[arg-type]
    assert filed.created is True
    assert sleeps == [1.0]
    requests = httpx_mock.get_requests()
    assert len(requests) == 2
    for request, exchange in zip(requests, fx["exchanges"]):
        assert_request(request, exchange)

    limited = fx["exchanges"][0]
    respond(httpx_mock, limited)
    with pytest.raises(SigningError) as err:
        _approve(client)
    assert (err.value.code, err.value.retry_after) == ("signing_rate_limited", 1.0)
    assert sleeps == [1.0], "approve is never retried"
    assert len(httpx_mock.get_requests()) == 3


DRIVERS: Dict[str, Driver] = {
    "entity_state": entity_state,
    "entity_state_as_of_valid": entity_state_as_of_valid,
    "entity_state_not_modified": entity_state_not_modified,
    "event_feed": event_feed,
    "event_feed_epoch_changed": event_feed_epoch_changed,
    "events_query_valid_time": events_query_valid_time,
    "events_query_with_entity_version": events_query_with_entity_version,
    "rate_limited_retry_after": rate_limited_retry_after,
    "read_model_commit": read_model_commit,
    "read_model_commit_conflict": read_model_commit_conflict,
    "read_model_page": read_model_page,
    "read_model_unchanged": read_model_unchanged,
    "search_capacity": search_capacity,
    "search_hybrid": search_hybrid,
    "search_index_building": search_index_building,
    "search_semantic": search_semantic,
    "signing_approve": signing_approve,
    "signing_cancel": signing_cancel,
    "signing_digest_mismatch": _signing_refusal("digest_mismatch"),
    "signing_file": signing_file,
    "signing_file_idempotent": signing_file_idempotent,
    "signing_get_issued": signing_get_issued,
    "signing_key_get": signing_key_get,
    "signing_keys_list": signing_keys_list,
    "signing_list": signing_list,
    "signing_pending_limit": signing_pending_limit,
    "signing_rate_limited": signing_rate_limited,
    "signing_reject": signing_reject,
    "signing_request_expired": _signing_refusal("request_expired"),
    "signing_request_not_pending": _signing_refusal("request_not_pending"),
    "view_changes": view_changes,
    "view_changes_empty_after_wait": view_changes_empty_after_wait,
    "view_changes_reset": view_changes_reset,
    "view_define": view_define,
    "view_define_invalid": view_define_invalid,
    "view_entities_page_1": view_entities_page_1,
    "view_entities_page_2": view_entities_page_2,
    "view_get": view_get,
    "view_latest": view_latest,
    "view_latest_not_found": view_latest_not_found,
    "view_latest_not_modified": view_latest_not_modified,
    "views_list": views_list,
}


def test_fixtures_exist() -> None:
    assert fixture_names(), "no fixtures found in sdks/contract/fixtures"


def test_every_fixture_has_a_driver() -> None:
    unconsumed = set(fixture_names()) - set(DRIVERS) - set(QUEUE_DRIVERS)
    assert not unconsumed, f"fixtures with no runner: {sorted(unconsumed)}"
    assert set(fixture_names()) == set(DRIVERS) | set(QUEUE_DRIVERS)
    assert not set(DRIVERS) & set(QUEUE_DRIVERS)


@pytest.mark.parametrize("name", [n for n in fixture_names() if not n.startswith("queue_")])
def test_fixture(name: str, httpx_mock: HTTPXMock) -> None:
    fixture = load(name)
    assert fixture["name"] == name
    with AllSourceClient(api_key="test-key", base_url=BASE_URL) as client:
        DRIVERS[name](client, httpx_mock, fixture)


@pytest.mark.parametrize("mode", ["sync", "async"])
@pytest.mark.parametrize("name", [n for n in fixture_names() if n.startswith("queue_")])
async def test_queue_fixture(name: str, mode: str) -> None:
    fixture = load(name)
    assert fixture["name"] == name
    assert ("exchanges" in fixture) != ("request" in fixture)
    script = Script.from_fixture(fixture, asynchronous=mode == "async")
    harness = Harness(script, mode)
    try:
        await QUEUE_DRIVERS[name](harness, fixture)
    finally:
        await harness.close()
    assert script.errors == []
    assert len(script.requests) == len(script.exchanges), (
        f"served {len(script.requests)} of {len(script.exchanges)} exchanges"
    )


class _AsyncDriven:
    """Runs a sync fixture driver against `AllSourceAsyncClient`: coroutine
    methods run to completion on `loop`, and a sync `_sleep` the driver installs
    becomes the awaitable the async client expects. The async client has its
    own send loop, so the no-retry rules are proven on it separately."""

    def __init__(self, client: AllSourceAsyncClient, loop: asyncio.AbstractEventLoop) -> None:
        object.__setattr__(self, "_client", client)
        object.__setattr__(self, "_loop", loop)

    def __getattr__(self, name: str) -> Any:
        value = getattr(self._client, name)
        if not inspect.iscoroutinefunction(value):
            return value
        return lambda *args, **kwargs: self._loop.run_until_complete(value(*args, **kwargs))

    def __setattr__(self, name: str, value: Any) -> None:
        if name == "_sleep":
            sync_sleep = value

            async def sleep(seconds: float) -> None:
                sync_sleep(seconds)

            value = sleep
        setattr(self._client, name, value)


@pytest.mark.parametrize("name", [n for n in fixture_names() if n.startswith("signing_")])
def test_signing_fixture_async(name: str, httpx_mock: HTTPXMock) -> None:
    fixture = load(name)
    loop = asyncio.new_event_loop()
    client = AllSourceAsyncClient(api_key="test-key", base_url=BASE_URL)
    try:
        DRIVERS[name](_AsyncDriven(client, loop), httpx_mock, fixture)  # type: ignore[arg-type]
    finally:
        loop.run_until_complete(client.close())
        loop.close()

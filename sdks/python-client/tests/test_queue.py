"""Queue behaviour the contract fixtures cannot reach, for both clients."""

from __future__ import annotations

import asyncio
import dataclasses
import json
import threading
from datetime import datetime, timedelta, timezone
from email.utils import format_datetime
from typing import Any, Dict, List, Optional

import httpx
import pytest

from allsource_client import (
    AllSourceAsyncClient,
    AllSourceClient,
    AllSourceError,
    AsyncQueue,
    EventRejected,
    InvalidQueueInput,
    ItemNotOpen,
    LeaseLost,
    OutcomeUnknown,
    Queue,
    QueueDefinitionMismatch,
    QuotaExceeded,
    RateLimitedError,
    SweepResult,
    VersionConflictError,
)
from allsource_client import _queue_core as core
from tests.contract import load
from tests.queue_harness import BASE_URL, Harness, Script

MODES = ["sync", "async"]
NOW = datetime(2026, 12, 5, 10, 0, tzinfo=timezone.utc)
DEFINITION = load("queue_view_define")["exchanges"][1]["request"]["body"]
ULIDS = [f"01M92T7720BGX9W5YK{n:08d}" for n in range(30)]


def answer(status: int, body: Any = None, headers: Optional[Dict[str, str]] = None) -> Dict[str, Any]:
    return {"request": None, "response": {"status": status, "headers": headers or {}, "body": body}}


def no_answer() -> Dict[str, Any]:
    return {"request": None, "response": None}


def view_ok() -> Dict[str, Any]:
    return answer(200, {"view": "queue_triage", "definition": DEFINITION, "generation": 1, "revision": 6})


def ok(version: int) -> Dict[str, Any]:
    return answer(200, {"event_id": "e", "timestamp": "2026-12-05T10:00:00.012Z", "version": version})


def conflict() -> Dict[str, Any]:
    return answer(409, {"error": "version_conflict", "expected_version": 1, "current_version": 2})


def row(item: str, *, lane: str = "urgent", seq: Any = 1, status: str = "enqueued", **state: Any) -> Dict[str, Any]:
    body: Dict[str, Any] = {
        "attempts": 0,
        "expires_at": "2026-12-19T09:58:00.000Z",
        "lane": lane,
        "rank": "500000000",
        "seq": seq,
        "status": status,
    }
    body.update(state)
    body = {k: v for k, v in body.items() if v is not None}
    return {"key": f"{lane}:500000000:queue:triage:item:{item}", "state": body, "version": 3}


def page(rows: List[Dict[str, Any]], revision: int = 6, next_key: Optional[str] = None) -> Dict[str, Any]:
    return answer(200, {"view": "queue_triage", "rows": rows, "next": next_key, "revision": revision})


def changes(revision: int = 6) -> Dict[str, Any]:
    return answer(200, {"view": "queue_triage", "changes": [], "revision": revision, "caught_up": True})


def events(*items: Dict[str, Any]) -> Dict[str, Any]:
    return answer(200, {"events": list(items), "count": len(items)})


def event(event_type: str, version: int, payload: Dict[str, Any]) -> Dict[str, Any]:
    return {
        "id": f"ev-{version}",
        "event_type": event_type,
        "entity_id": f"queue:triage:item:{ULIDS[0]}",
        "payload": payload,
        "timestamp": "2026-12-05T09:59:00.000Z",
        "version": version,
    }


def harness(mode: str, exchanges: List[Dict[str, Any]], ids: Optional[List[str]] = None) -> Harness:
    return Harness(Script(exchanges, ids=ids, asynchronous=mode == "async"), mode)


def posts(h: Harness) -> List[Dict[str, Any]]:
    return [json.loads(r.content) for r in h.script.requests if r.method == "POST"]


def paths(h: Harness) -> List[str]:
    return [f"{r.method} {r.url.path}" for r in h.script.requests]


async def claimed(h: Harness, **options: Any) -> Any:
    stream = h.work(h.queue(**options))
    job = await h.next_job(stream)
    assert job is not None
    return job


CLAIM = [view_ok(), page([row(ULIDS[0])]), ok(2)]


# --- No client retry, breaker or gate ---


@pytest.mark.parametrize("mode", MODES)
async def test_a_failed_queue_read_is_sent_once(mode: str) -> None:
    h = harness(mode, [answer(503)] * 10)
    q = h.queue()
    for n in range(10):
        with pytest.raises(RateLimitedError):
            await h.call(q.list, lane="urgent")
        assert len(h.script.requests) == n + 1
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_connection_error_on_a_read_is_sent_once(mode: str) -> None:
    h = harness(mode, [no_answer(), answer(200, {"rows": [], "revision": 1})])
    q = h.queue()
    with pytest.raises(httpx.TransportError):
        await h.call(q.list, lane="urgent")
    assert len(h.script.requests) == 1
    await h.call(q.list, lane="urgent")
    assert len(h.script.requests) == 2
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_twenty_claim_conflicts_leave_the_next_claim_sent(mode: str) -> None:
    rows = [row(ULIDS[n]) for n in range(21)]
    h = harness(mode, [view_ok(), page(rows)] + [conflict()] * 20 + [ok(2)])
    job = await claimed(h, lanes=["urgent"], page_limit=25)
    assert job.id == ULIDS[20]
    assert [p["entity_id"] for p in posts(h)] == [f"queue:triage:item:{u}" for u in ULIDS[:21]]
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_named_refusal_is_sent_at_most_three_times(mode: str) -> None:
    refusal = answer(503, {"error": "archive_index_incomplete"}, {"Retry-After": "1"})
    h = harness(mode, [view_ok(), refusal, refusal, refusal], ids=[ULIDS[0]])
    with pytest.raises(RateLimitedError):
        await h.call(h.queue().enqueue, lane="urgent")
    assert len(posts(h)) == 3
    assert h.script.sleeps == [timedelta(seconds=1)] * 2
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_schema_violation_is_raised_and_not_resent(mode: str) -> None:
    rejected = answer(422, {"error": {"code": "schema_violation", "message": "lane must be short"}})
    h = harness(mode, [view_ok(), rejected], ids=[ULIDS[0]])
    with pytest.raises(EventRejected) as err:
        await h.call(h.queue().enqueue, lane="urgent")
    assert "lane must be short" in err.value.detail
    assert len(posts(h)) == 1
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_another_4xx_is_raised_unchanged_and_not_resent(mode: str) -> None:
    h = harness(mode, [view_ok(), answer(403, {"error": "forbidden"})], ids=[ULIDS[0]])
    with pytest.raises(AllSourceError) as err:
        await h.call(h.queue().enqueue, lane="urgent")
    assert err.value.status_code == 403
    assert len(posts(h)) == 1
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_an_enqueue_ambiguous_twice_is_outcome_unknown(mode: str) -> None:
    h = harness(mode, [view_ok(), no_answer(), events(), answer(503)], ids=[ULIDS[0]])
    with pytest.raises(OutcomeUnknown) as err:
        await h.call(h.queue().enqueue, lane="urgent")
    assert err.value.id == ULIDS[0]
    assert len(posts(h)) == 2
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_failed_outcome_read_is_outcome_unknown(mode: str) -> None:
    h = harness(mode, CLAIM + [answer(500), answer(500)])
    job = await claimed(h)
    with pytest.raises(OutcomeUnknown):
        await h.call(job.complete)
    assert len(posts(h)) == 2
    await h.close()


# --- Ambiguous claims ---


@pytest.mark.parametrize("mode", MODES)
async def test_an_ambiguous_claim_won_by_another_worker_is_not_resent(mode: str) -> None:
    other = event(
        "queue.triage.item.claimed",
        2,
        {"lane": "urgent", "rank": "500000000", "seq": 2, "worker": "worker-9",
         "lease_until": "2026-12-05T10:05:00.000Z", "attempt": 1},
    )
    h = harness(mode, [view_ok(), page([row(ULIDS[0])]), answer(503), events(other), changes()])
    stream = h.work(h.queue(lanes=["urgent"]))
    assert await h.next_job(stream) is None
    assert paths(h) == [
        "GET /api/v1/views/queue_triage",
        "GET /api/v1/views/queue_triage/entities",
        "POST /api/v1/events",
        "GET /api/v1/events/query",
        "GET /api/v1/views/queue_triage/changes",
    ]
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_an_ambiguous_claim_whose_read_fails_is_left_for_its_lease(mode: str) -> None:
    h = harness(mode, [view_ok(), page([row(ULIDS[0])]), answer(503), no_answer(), changes()])
    stream = h.work(h.queue(lanes=["urgent"]))
    assert await h.next_job(stream) is None
    assert len(posts(h)) == 1
    await h.close()


# --- Claimable rows ---


@pytest.mark.parametrize("mode", MODES)
async def test_rows_that_are_not_claimable_send_no_claim(mode: str) -> None:
    rows = [
        row(ULIDS[0], status="claimed", worker="w", lease_until="2026-12-05T10:01:00.000Z", attempts=5),
        row(ULIDS[1], status="retry_scheduled", not_before="2026-12-05T10:00:30.000Z", attempts=1),
        row(ULIDS[2], seq=None),
        row(ULIDS[3], seq="1"),
        row(ULIDS[4], expires_at="2026-12-05T09:00:00.000Z"),
    ]
    h = harness(mode, [view_ok(), page(rows), changes()])
    stream = h.work(h.queue(lanes=["urgent"]))
    assert await h.next_job(stream) is None
    assert posts(h) == []
    assert dict(h.script.requests[-1].url.params)["wait"] == "20"
    await h.close()


# --- Inputs refused before any request ---


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize(
    "field, kwargs",
    [
        ("lane", {"lane": "bulk"}),
        ("lane", {"lane": "Urgent"}),
        ("rank", {"rank": 1_000_000_000}),
        ("rank", {"rank": -1}),
        ("rank", {"rank": True}),
        ("ref", {"ref": "r" * 257}),
        ("data", {"data": ["not", "an", "object"]}),
        ("data", {"data": {"when": datetime(2026, 1, 1)}}),
    ],
)
async def test_bad_enqueue_input_sends_nothing(mode: str, field: str, kwargs: Dict[str, Any]) -> None:
    h = harness(mode, [], ids=[ULIDS[0]])
    with pytest.raises(InvalidQueueInput) as err:
        await h.call(h.queue().enqueue, **kwargs)
    assert err.value.field == field
    assert h.script.requests == []
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_an_id_that_is_not_a_ulid_is_refused(mode: str) -> None:
    h = harness(mode, [], ids=["not-a-ulid"])
    with pytest.raises(InvalidQueueInput) as err:
        await h.call(h.queue().enqueue, lane="urgent")
    assert err.value.field == "id"
    assert h.script.requests == []
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_bad_worker_sends_nothing(mode: str) -> None:
    h = harness(mode, [])
    stream = h.work(h.queue(), worker="worker 1")
    with pytest.raises(InvalidQueueInput) as err:
        await h.next_job(stream)
    assert err.value.field == "worker"
    assert h.script.requests == []
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_an_id_with_a_trailing_newline_is_refused(mode: str) -> None:
    h = harness(mode, [], ids=[ULIDS[0] + "\n"])
    with pytest.raises(InvalidQueueInput) as err:
        await h.call(h.queue().enqueue, lane="urgent")
    assert err.value.field == "id"
    assert h.script.requests == []
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_worker_with_a_trailing_newline_sends_nothing(mode: str) -> None:
    h = harness(mode, [])
    stream = h.work(h.queue(), worker="worker-1\n")
    with pytest.raises(InvalidQueueInput) as err:
        await h.next_job(stream)
    assert err.value.field == "worker"
    assert h.script.requests == []
    await h.close()


def test_a_queue_name_with_a_trailing_newline_is_refused() -> None:
    with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
        with pytest.raises(InvalidQueueInput):
            client.queue("triage\n")


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize(
    "forge",
    [
        {"seq": 0},
        {"seq": True},
        {"lane": "default"},
        {"rank": 1},
        {"id": ULIDS[1]},
        {"entity_id": f"queue:other:item:{ULIDS[0]}"},
        {"key": f"urgent:500000000:queue:triage:item:{ULIDS[0]}\n"},
    ],
)
async def test_dismiss_refuses_a_forged_row(mode: str, forge: Dict[str, Any]) -> None:
    h = harness(mode, [page([row(ULIDS[0])])])
    q = h.queue()
    listed = await h.call(q.list, lane="urgent")
    forged = dataclasses.replace(listed.rows[0], **forge)
    with pytest.raises(InvalidQueueInput) as err:
        await h.call(q.dismiss, forged)
    assert err.value.field == "item"
    assert len(h.script.requests) == 1
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_dismiss_by_id_alone_is_refused(mode: str) -> None:
    h = harness(mode, [])
    with pytest.raises(InvalidQueueInput) as err:
        await h.call(h.queue().dismiss, ULIDS[0])
    assert err.value.field == "item"
    assert h.script.requests == []
    await h.close()


@pytest.mark.parametrize(
    "options",
    [{"lanes": []}, {"lanes": ["a:b"]}, {"lanes": ["x", "x"]}, {"lease": timedelta(0)}, {"max_attempts": 0}],
)
def test_bad_queue_options_are_refused(options: Dict[str, Any]) -> None:
    with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
        with pytest.raises(InvalidQueueInput):
            client.queue("triage", **options)


def test_the_queue_has_no_instruction_outside_the_set() -> None:
    for cls in (Queue, AsyncQueue):
        for name in ("delete_view", "append", "ingest", "define_view", "write"):
            assert not hasattr(cls, name), (cls, name)


# --- Reason and payload cap ---


def test_reason_is_cut_at_a_utf8_boundary() -> None:
    assert core.cut_reason("é" * 600).encode("utf-8") == ("é" * 512).encode("utf-8")
    cut = core.cut_reason("a" + "é" * 600)
    assert len(cut.encode("utf-8")) == 1023
    assert cut == "a" + "é" * 511
    assert core.cut_reason("short") == "short"


@pytest.mark.parametrize("mode", MODES)
async def test_fail_sends_the_cut_reason(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(3)])
    job = await claimed(h)
    await h.call(job.fail, reason="a" + "é" * 600)
    payload = posts(h)[-1]["payload"]
    assert payload["reason"] == "a" + "é" * 511
    assert posts(h)[-1]["event_type"] == "queue.triage.item.retry_scheduled"
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_fail_without_retry_dead_letters(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(3)])
    job = await claimed(h)
    await h.call(job.fail, reason="bad input", retry=False)
    assert posts(h)[-1]["event_type"] == "queue.triage.item.dead_lettered"
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_retry_backoff_is_capped_at_the_lease(mode: str) -> None:
    rows = [row(ULIDS[0], status="retry_scheduled", attempts=3, not_before="2026-12-05T09:00:00.000Z")]
    h = harness(mode, [view_ok(), page(rows), ok(2), ok(3)])
    job = await claimed(h, retry_backoff=timedelta(minutes=2))
    await h.call(job.fail, reason="again")
    assert posts(h)[-1]["payload"]["not_before"] == "2026-12-05T10:05:00.000Z"
    await h.close()


# --- Job state ---


@pytest.mark.parametrize("mode", MODES)
async def test_a_job_whose_write_got_409_sends_nothing_more(mode: str) -> None:
    h = harness(mode, CLAIM + [conflict()])
    job = await claimed(h)
    with pytest.raises(LeaseLost):
        await h.call(job.release)
    for op in (job.release, job.complete, job.extend):
        with pytest.raises(LeaseLost):
            await h.call(op)
    with pytest.raises(LeaseLost):
        await h.call(job.fail, reason="x")
    assert len(h.script.requests) == 4
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_settled_job_sends_nothing_more(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(3)])
    job = await claimed(h)
    await h.call(job.complete)
    with pytest.raises(LeaseLost):
        await h.call(job.release)
    await h.call(job.progress, {"pct": 1})
    assert len(h.script.requests) == 4
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_second_job_data_sends_nothing(mode: str) -> None:
    enqueued = event("queue.triage.item.enqueued", 1, {"lane": "urgent", "seq": 1})
    h = harness(mode, CLAIM + [events(enqueued)])
    job = await claimed(h)
    assert await h.call(job.data) is None
    assert await h.call(job.data) is None
    assert len(h.script.requests) == 4
    await h.close()


# --- Progress coalescing and auto-extend over a scripted clock ---


class GatedSleep:
    """A sleep seam that waits for the test to open the gate, then wakes at call time + delay.

    The clock must not move before the gate opens: the sync flush runs on its own thread,
    and an early move would open the progress window under the test's next call.
    """

    def __init__(self, script: Script, mode: str) -> None:
        self.script = script
        self.thread_gate = threading.Event()
        self.async_gate = asyncio.Event() if mode == "async" else None

    def _wake(self, wake_at: datetime, delay: timedelta) -> None:
        self.script.sleeps.append(delay)
        self.script.clock = max(self.script.clock, wake_at)

    def sync(self, delay: timedelta) -> None:
        wake_at = self.script.clock + delay
        self.thread_gate.wait(5)
        self._wake(wake_at, delay)

    async def asynchronous(self, delay: timedelta) -> None:
        wake_at = self.script.clock + delay
        assert self.async_gate is not None
        await asyncio.wait_for(self.async_gate.wait(), 5)
        self._wake(wake_at, delay)

    def seam(self) -> Any:
        return self.asynchronous if self.async_gate is not None else self.sync

    def open(self) -> None:
        self.thread_gate.set()
        if self.async_gate is not None:
            self.async_gate.set()


async def _settle(h: Harness) -> None:
    for _ in range(20):
        await asyncio.sleep(0.01)


@pytest.mark.parametrize("mode", MODES)
async def test_progress_sends_the_latest_value_once_per_window(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(57), ok(58)])
    gate = GatedSleep(h.script, mode)
    job = await claimed(h, sleep=gate.seam())
    await h.call(job.progress, {"pct": 1})
    h.script.clock += timedelta(seconds=10)
    await h.call(job.progress, {"pct": 2})
    h.script.clock += timedelta(seconds=10)
    await h.call(job.progress, {"pct": 3})
    assert len(h.script.requests) == 4
    gate.open()
    await h.wait_for_requests(5)
    sent = [p["payload"]["data"] for p in posts(h) if p["event_type"].endswith("progress.reported")]
    assert sent == [{"pct": 1}, {"pct": 3}]
    assert all("expected_version" not in p for p in posts(h)[1:])
    assert posts(h)[-1]["payload"]["seq_at_report"] == 2
    assert len(h.script.sleeps) == 1
    assert h.script.clock == NOW + timedelta(seconds=60)
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_complete_discards_a_pending_progress_value(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(57), ok(3)])
    gate = GatedSleep(h.script, mode)
    job = await claimed(h, sleep=gate.seam())
    await h.call(job.progress, {"pct": 1})
    h.script.clock += timedelta(seconds=5)
    await h.call(job.progress, {"pct": 2})
    await h.call(job.complete)
    gate.open()
    await _settle(h)
    assert [p["event_type"] for p in posts(h)] == [
        "queue.triage.item.claimed",
        "queue.triage.progress.reported",
        "queue.triage.item.completed",
    ]
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_a_failed_progress_send_is_dropped(mode: str) -> None:
    h = harness(mode, CLAIM + [answer(500), ok(3)])
    job = await claimed(h)
    await h.call(job.progress, {"pct": 1})
    await h.call(job.complete)
    assert len(posts(h)) == 3
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_auto_extend_fires_at_half_the_lease(mode: str) -> None:
    h = harness(mode, CLAIM + [ok(3)])
    job = await claimed(h)
    h.script.clock = NOW + timedelta(seconds=151)
    await h.wait_for_requests(4)
    extend = posts(h)[-1]
    assert extend["event_type"] == "queue.triage.item.claimed"
    assert extend["expected_version"] == 2
    assert extend["payload"]["seq"] == 3
    assert extend["payload"]["attempt"] == 1
    assert extend["payload"]["lease_until"] == "2026-12-05T10:07:31.000Z"
    await h.call(job.extend)
    assert len(h.script.requests) == 4
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_auto_extend_does_not_fire_before_half_the_lease(mode: str) -> None:
    h = harness(mode, CLAIM)
    job = await claimed(h)
    h.script.clock = NOW + timedelta(seconds=149)
    await _settle(h)
    await h.call(job.extend)
    assert len(h.script.requests) == 3
    await h.close()


@pytest.fixture
def fast_watch(monkeypatch: pytest.MonkeyPatch) -> None:
    from allsource_client import async_queue, queue

    monkeypatch.setattr(queue, "_WATCH_POLL_SECONDS", 0.01)
    monkeypatch.setattr(async_queue, "_WATCH_POLL_SECONDS", 0.01)


@pytest.mark.parametrize("mode", MODES)
async def test_a_quota_answer_to_an_extend_stops_auto_extend_and_ends_work(
    mode: str, fast_watch: None
) -> None:
    h = harness(mode, CLAIM + [answer(429, {"error": "quota_exceeded"})])
    stream = h.work(h.queue())
    assert await h.next_job(stream) is not None
    h.script.clock = NOW + timedelta(seconds=151)
    await h.wait_for_requests(4)
    h.script.clock = NOW + timedelta(seconds=600)
    await _settle(h)
    assert len(h.script.requests) == 4
    with pytest.raises(QuotaExceeded) as err:
        await h.next_job(stream)
    assert err.value.status == 429
    assert len(h.script.requests) == 4
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_an_unknown_extend_outcome_waits_half_the_lease(mode: str, fast_watch: None) -> None:
    h = harness(mode, CLAIM + [no_answer(), no_answer(), ok(3)])
    await claimed(h)
    h.script.clock = NOW + timedelta(seconds=151)
    await h.wait_for_requests(5)
    await _settle(h)
    assert len(h.script.requests) == 5
    h.script.clock = NOW + timedelta(seconds=151 + 149)
    await _settle(h)
    assert len(h.script.requests) == 5
    h.script.clock = NOW + timedelta(seconds=151 + 150)
    await h.wait_for_requests(6)
    assert [p["event_type"] for p in posts(h)] == ["queue.triage.item.claimed"] * 3
    await h.close()


# --- View definition ---


@pytest.mark.parametrize("mode", MODES)
async def test_work_never_calls_migrate_view(mode: str, monkeypatch: pytest.MonkeyPatch) -> None:
    def refuse(*args: Any, **kwargs: Any) -> None:
        raise AssertionError("work() called migrate_view")

    monkeypatch.setattr(Queue, "migrate_view", refuse)
    monkeypatch.setattr(AsyncQueue, "migrate_view", refuse)
    other = dict(DEFINITION, key="{entity_id}")
    h = harness(mode, [answer(200, {"view": "queue_triage", "definition": other, "generation": 5})])
    stream = h.work(h.queue())
    with pytest.raises(QueueDefinitionMismatch) as err:
        await h.next_job(stream)
    assert err.value.stored_generation == 5
    assert len(h.script.requests) == 1
    await h.close()


def test_the_definition_is_the_designs() -> None:
    assert core.queue_definition("triage") == DEFINITION


@pytest.mark.parametrize("mode", MODES)
async def test_view_info_is_read_once_per_process(mode: str) -> None:
    h = harness(mode, [view_ok(), ok(1), ok(1)], ids=ULIDS[:2])
    q = h.queue()
    await h.call(q.enqueue, lane="urgent")
    await h.call(h.queue().enqueue, lane="urgent")
    assert len(h.script.requests) == 3
    await h.close()


# --- Sweep and dismiss recovery limits ---


AGED = row(ULIDS[0], lane="default", expires_at="2026-12-05T09:00:00.000Z")


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize(
    "newest",
    [
        event("queue.triage.item.completed", 2, {"lane": "default", "rank": "500000000"}),
        event("billing.charge.created", 2, {}),
        event("queue.other.item.released", 2, {}),
        event("queue.triage.item.claimed", 2, {"lane": "default", "seq": 2, "worker": "w",
                                               "lease_until": "2026-12-05T10:04:00.000Z"}),
    ],
)
async def test_sweep_does_not_retry_after_a_terminal_foreign_or_sdk_event(
    mode: str, newest: Dict[str, Any]
) -> None:
    h = harness(mode, [page([AGED]), conflict(), events(newest)])
    assert await h.call(h.queue(lanes=["default"]).sweep) == SweepResult(expired=0)
    assert len(h.script.requests) == 3
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_sweep_sends_no_third_request_after_a_second_conflict(mode: str) -> None:
    drifted = event("queue.triage.item.released", 4, {"lane": "default", "rank": "500000000"})
    h = harness(mode, [page([AGED]), conflict(), events(drifted), conflict()])
    assert await h.call(h.queue(lanes=["default"]).sweep) == SweepResult(expired=0)
    assert [p["expected_version"] for p in posts(h)] == [1, 4]
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_sweep_skips_rows_that_are_held_or_not_aged(mode: str) -> None:
    rows = [
        row(ULIDS[0], lane="default"),
        row(ULIDS[1], lane="default", status="claimed", worker="w",
            lease_until="2026-12-05T10:04:00.000Z", expires_at="2026-12-05T09:00:00.000Z"),
    ]
    h = harness(mode, [page(rows)])
    assert await h.call(h.queue(lanes=["default"]).sweep) == SweepResult(expired=0)
    assert posts(h) == []
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_dismiss_retries_once_over_a_live_claim(mode: str) -> None:
    live = event("queue.triage.item.claimed", 2, {"lane": "urgent", "seq": 2, "worker": "w",
                                                  "lease_until": "2026-12-05T10:04:00.000Z"})
    h = harness(mode, [page([row(ULIDS[0])]), conflict(), events(live), ok(3)])
    q = h.queue()
    listed = await h.call(q.list, lane="urgent")
    await h.call(q.dismiss, listed.rows[0])
    assert [(p["expected_version"], p["payload"]["seq"]) for p in posts(h)] == [(1, 2), (2, 3)]
    assert h.script.requests[2].headers["X-Consistency"] == "strong"
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_dismiss_raises_item_not_open_after_a_second_conflict(mode: str) -> None:
    drifted = event("queue.triage.item.released", 4, {"lane": "urgent"})
    h = harness(mode, [page([row(ULIDS[0])]), conflict(), events(drifted), conflict()])
    q = h.queue()
    listed = await h.call(q.list, lane="urgent")
    with pytest.raises(ItemNotOpen) as err:
        await h.call(q.dismiss, listed.rows[0])
    assert err.value.id == ULIDS[0]
    assert len(h.script.requests) == 4
    await h.close()


@pytest.mark.parametrize("mode", MODES)
async def test_dismiss_of_a_closed_item_raises_item_not_open(mode: str) -> None:
    done = event("queue.triage.item.completed", 2, {"lane": "urgent"})
    h = harness(mode, [page([row(ULIDS[0])]), conflict(), events(done)])
    q = h.queue()
    listed = await h.call(q.list, lane="urgent")
    with pytest.raises(ItemNotOpen):
        await h.call(q.dismiss, listed.rows[0])
    assert len(h.script.requests) == 3
    await h.close()


# --- One long-poll per process per queue ---


async def test_two_async_work_loops_share_one_held_request() -> None:
    held: List[int] = []
    gate = asyncio.Event()
    stop = asyncio.Event()

    async def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes"):
            held.append(1)
            await gate.wait()
            return httpx.Response(200, json={"changes": [], "revision": 7, "caught_up": True})
        if request.url.path.endswith("/entities"):
            return httpx.Response(200, json={"rows": [], "next": None, "revision": 7})
        return httpx.Response(200, json={"view": "queue_triage", "definition": DEFINITION, "generation": 1})

    client = AllSourceAsyncClient(api_key="k", base_url=BASE_URL)
    client._http = httpx.AsyncClient(base_url=BASE_URL, transport=httpx.MockTransport(handler))
    q = client.queue("triage", lanes=["urgent"], clock=lambda: NOW)
    loops = [q.work(worker=f"w{n}", stop=stop) for n in range(4)]
    tasks = [asyncio.ensure_future(loop.__anext__()) for loop in loops]
    for _ in range(50):
        await asyncio.sleep(0.01)
    assert len(held) == 1
    stop.set()
    gate.set()
    for task in tasks:
        with pytest.raises(StopAsyncIteration):
            await task
    await client.close()


def test_two_sync_work_loops_share_one_held_request() -> None:
    held: List[int] = []
    gate = threading.Event()
    stop = threading.Event()
    lock = threading.Lock()

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/changes"):
            with lock:
                held.append(1)
            gate.wait(5)
            return httpx.Response(200, json={"changes": [], "revision": 7, "caught_up": True})
        if request.url.path.endswith("/entities"):
            return httpx.Response(200, json={"rows": [], "next": None, "revision": 7})
        return httpx.Response(200, json={"view": "queue_triage", "definition": DEFINITION, "generation": 1})

    client = AllSourceClient(api_key="k", base_url=BASE_URL)
    client._http = httpx.Client(base_url=BASE_URL, transport=httpx.MockTransport(handler))
    q = client.queue("triage", lanes=["urgent"], clock=lambda: NOW)
    results: List[Any] = []
    threads = [
        threading.Thread(target=lambda n=n: results.append(next(q.work(worker=f"w{n}", stop=stop), None)))
        for n in range(4)
    ]
    for thread in threads:
        thread.start()
    for _ in range(100):
        if held:
            break
        threading.Event().wait(0.01)
    threading.Event().wait(0.2)
    assert len(held) == 1
    stop.set()
    gate.set()
    for thread in threads:
        thread.join(5)
    assert results == [None] * 4
    client.close()


# --- Defaults: ids, random, Retry-After, backoff ---


def test_default_ids_are_monotonic_ulids() -> None:
    gen = core.UlidSource()
    same = [gen.next(NOW) for _ in range(50)]
    later = gen.next(NOW + timedelta(milliseconds=1))
    assert all(core.ULID.fullmatch(i) for i in same + [later])
    assert same == sorted(same) and len(set(same)) == 50
    assert later > same[-1]
    assert same[0][:10] == core.encode_ulid(int(NOW.timestamp() * 1000) << 80)[:10]


def test_default_random_is_in_unit_interval() -> None:
    values = [core.default_random() for _ in range(200)]
    assert all(0.0 <= v < 1.0 for v in values)


@pytest.mark.parametrize(
    "value, seconds",
    [("2", 2), ("0", 0), ("120", 60), ("1.5", None), ("soon", None), ("", None), (None, None)],
)
def test_retry_after_rule(value: Optional[str], seconds: Optional[int]) -> None:
    expected = None if seconds is None else timedelta(seconds=seconds)
    assert core.retry_after(value, NOW) == expected


def test_retry_after_date_is_relative_to_the_clock_seam() -> None:
    header = format_datetime(NOW + timedelta(seconds=10), usegmt=True)
    assert core.retry_after(header, NOW) == timedelta(seconds=10)
    assert core.retry_after(format_datetime(NOW - timedelta(seconds=10), usegmt=True), NOW) == timedelta(0)


def test_backoff_is_full_jitter_capped_at_twenty_seconds() -> None:
    assert core.backoff(0, lambda: 0.5) == timedelta(milliseconds=125)
    assert core.backoff(3, lambda: 0.5) == timedelta(milliseconds=1000)
    assert core.backoff(10, lambda: 0.5) == timedelta(milliseconds=10000)
    assert core.backoff(10, lambda: 0.0) == timedelta(0)


# --- Conditional append and per-request caller on the clients ---


def test_ingest_sends_expected_version_and_caller(httpx_mock: Any) -> None:
    httpx_mock.add_response(json={"event_id": "e", "timestamp": "t", "version": 4})
    httpx_mock.add_response(
        status_code=409, json={"error": "version_conflict", "expected_version": 3, "current_version": 5}
    )
    with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
        event_ = client.ingest("a.b", "e-1", {"x": 1}, expected_version=3, caller="svc.ingest")
        assert event_.version == 4
        with pytest.raises(VersionConflictError) as err:
            client.ingest("a.b", "e-1", {"x": 1}, expected_version=3)
    assert err.value.current_version == 5
    first, second = httpx_mock.get_requests()
    assert json.loads(first.content)["expected_version"] == 3
    assert first.headers["X-Allsource-Caller"] == "svc.ingest"
    assert "X-Allsource-Caller" not in second.headers


async def test_async_ingest_sends_expected_version_and_caller(httpx_mock: Any) -> None:
    httpx_mock.add_response(json={"event_id": "e", "timestamp": "t", "version": 1})
    async with AllSourceAsyncClient(api_key="k", base_url=BASE_URL) as client:
        await client.ingest("a.b", "e-1", {}, expected_version=0, caller="svc.ingest")
    request = httpx_mock.get_requests()[0]
    assert json.loads(request.content)["expected_version"] == 0
    assert request.headers["X-Allsource-Caller"] == "svc.ingest"


def test_a_view_name_with_a_trailing_newline_is_refused() -> None:
    with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
        with pytest.raises(ValueError):
            client.get_view("orders\n")


@pytest.mark.parametrize("caller", ["Bad Caller", "svc.ingest\n"])
def test_ingest_refuses_a_bad_caller(caller: str) -> None:
    with AllSourceClient(api_key="k", base_url=BASE_URL) as client:
        with pytest.raises(ValueError):
            client.ingest("a.b", "e-1", {}, caller=caller)

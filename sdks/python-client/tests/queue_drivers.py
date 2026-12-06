"""One driver per `queue_*` contract fixture, written once for the sync and async clients."""

from __future__ import annotations

from datetime import timedelta
from typing import Any, Awaitable, Callable, Dict

import pytest

from allsource_client import (
    InvalidQueueInput,
    Job,
    AsyncJob,
    LeaseLost,
    NotModified,
    PayloadTooLarge,
    QueueDefinitionMismatch,
    QueueEnqueued,
    QueuePage,
    QuotaExceeded,
    SweepResult,
    ViewInfo,
    ViewNotDefined,
    ViewsDisabled,
)
from tests.queue_harness import Harness, ts

QueueDriver = Callable[[Harness, Dict[str, Any]], Awaitable[None]]

ITEM = "01M92T7720BGX9W5YKA4FDPY5K"
ENQUEUED = QueueEnqueued(id="01M92TAW80BGX9W5YJTGRPB3J3", version=1)


async def _enqueue(h: Harness, **options: Any) -> Any:
    q = h.queue(**options)
    return await h.call(
        q.enqueue, lane="urgent", rank=42, ref="doc:4711", data={"subject": "Refund request"}
    )


async def _enqueue_ok(h: Harness, fx: Dict[str, Any]) -> None:
    assert await _enqueue(h) == ENQUEUED


async def _enqueue_archive_503(h: Harness, fx: Dict[str, Any]) -> None:
    assert await _enqueue(h) == ENQUEUED
    assert h.script.sleeps == [timedelta(seconds=1)]


async def _enqueue_quota(status: int, h: Harness) -> None:
    with pytest.raises(QuotaExceeded) as err:
        await _enqueue(h)
    assert err.value.status == status


async def _enqueue_payment_required(h: Harness, fx: Dict[str, Any]) -> None:
    await _enqueue_quota(402, h)


async def _enqueue_quota_exceeded(h: Harness, fx: Dict[str, Any]) -> None:
    await _enqueue_quota(429, h)


async def _enqueue_too_large(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    with pytest.raises(PayloadTooLarge) as err:
        await h.call(q.enqueue, lane="urgent", data={"blob": "x" * 3994})
    assert err.value.bytes == 4097
    assert err.value.limit == 4096
    assert "ref" in str(err.value)


async def _payload_boundary(h: Harness, fx: Dict[str, Any]) -> None:
    data = fx["exchanges"][1]["request"]["body"]["payload"]["data"]
    q = h.queue()
    result = await h.call(q.enqueue, lane="urgent", data=data)
    assert result == QueueEnqueued(id="01M92TAW80BGX9W5YJYDPC626Z", version=1)


async def _view_mismatch(h: Harness, fx: Dict[str, Any]) -> None:
    with pytest.raises(QueueDefinitionMismatch) as err:
        await _enqueue(h)
    assert err.value.stored_generation == 2


async def _view_missing_no_define(h: Harness, fx: Dict[str, Any]) -> None:
    with pytest.raises(ViewNotDefined):
        await _enqueue(h, define_view=False)


async def _views_disabled(h: Harness, fx: Dict[str, Any]) -> None:
    with pytest.raises(ViewsDisabled):
        await _enqueue(h)


async def _view_migrate(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    info = await h.call(q.migrate_view, 3)
    assert isinstance(info, ViewInfo)
    assert info.generation == 4


async def _view_migrate_moved(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    with pytest.raises(QueueDefinitionMismatch) as err:
        await h.call(q.migrate_view, 3)
    assert err.value.stored_generation == 4


async def _name_invalid(h: Harness, fx: Dict[str, Any]) -> None:
    with pytest.raises(InvalidQueueInput) as err:
        h.queue("Triage-1")
    assert err.value.field == "name"


async def _list_lane(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    page = await h.call(q.list, lane="urgent")
    assert isinstance(page, QueuePage)
    assert page.next is None
    assert page.revision == 6
    assert page.etag == fx["response"]["headers"]["ETag"]
    first, second = page.rows
    assert (first.id, first.lane, first.rank, first.status, first.seq, first.attempts) == (
        "01M92T1Q90BGX9W5YK2AM210VV",
        "urgent",
        500000000,
        "enqueued",
        1,
        0,
    )
    assert first.ref == "doc:4711"
    assert first.expires_at == ts("2026-12-19T09:55:00.000Z")
    assert first.worker is None and first.lease_until is None
    assert (second.status, second.worker, second.lease_until) == (
        "claimed",
        "worker-0",
        ts("2026-12-05T10:04:00.000Z"),
    )
    assert not hasattr(first, "data")


async def _list_not_modified(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    tag = fx["request"]["headers"]["If-None-Match"]
    assert await h.call(q.list, lane="urgent", if_none_match=tag) == NotModified(etag=tag)


async def _dismiss(h: Harness, fx: Dict[str, Any]) -> None:
    q = h.queue()
    page = await h.call(q.list, lane="urgent")
    assert await h.call(q.dismiss, page.rows[0], reason="duplicate") is None


async def _sweep(expired: int, h: Harness) -> None:
    q = h.queue()
    assert await h.call(q.sweep) == SweepResult(expired=expired)


async def _sweep_expire(h: Harness, fx: Dict[str, Any]) -> None:
    await _sweep(1, h)


async def _sweep_recover(h: Harness, fx: Dict[str, Any]) -> None:
    await _sweep(1, h)


async def _sweep_live_claim(h: Harness, fx: Dict[str, Any]) -> None:
    await _sweep(0, h)


async def _claimed_job(h: Harness) -> Any:
    stream = h.work(h.queue())
    job = await h.next_job(stream)
    assert isinstance(job, (Job, AsyncJob))
    return job


def _claim_driver(item: str, version: int, attempt: int) -> QueueDriver:
    async def drive(h: Harness, fx: Dict[str, Any]) -> None:
        job = await _claimed_job(h)
        assert (job.id, job.version, job.attempt, job.worker) == (item, version, attempt, "worker-1")
        assert job.entity_id == f"queue:triage:item:{item}"

    return drive


async def _no_job(h: Harness, fx: Dict[str, Any]) -> None:
    stream = h.work(h.queue())
    assert await h.next_job(stream) is None


async def _wait_unavailable(h: Harness, fx: Dict[str, Any]) -> None:
    await _no_job(h, fx)
    assert h.script.sleeps == [timedelta(seconds=2)]


async def _wait_payment_required(h: Harness, fx: Dict[str, Any]) -> None:
    stream = h.work(h.queue())
    with pytest.raises(QuotaExceeded) as err:
        await h.next_job(stream)
    assert err.value.status == 402


async def _job_data(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    assert await h.call(job.data) == {"subject": "Refund request"}
    assert await h.call(job.data) == {"subject": "Refund request"}


async def _complete(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    assert await h.call(job.complete, ref="reply:9f2c") is None
    assert h.script.sleeps == []


async def _complete_archive_503(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    await h.call(job.complete, ref="reply:9f2c")
    assert h.script.sleeps == [timedelta(seconds=30)]


async def _complete_lease_lost(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    with pytest.raises(LeaseLost) as err:
        await h.call(job.complete, ref="reply:9f2c")
    assert err.value.id == ITEM


async def _fail(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    assert await h.call(job.fail, reason="upstream timeout") is None


async def _release(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    assert await h.call(job.release) is None


async def _extend(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    h.script.clock = ts(fx["exchanges"][3]["now"])
    await h.call(job.extend)
    assert job.version == 3
    assert job.lease_until == ts("2026-12-05T10:07:31.000Z")


async def _progress(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    await h.call(job.progress, {"pct": 40})
    await h.wait_for_requests(4)


async def _progress_coalesced(h: Harness, fx: Dict[str, Any]) -> None:
    job = await _claimed_job(h)
    await h.call(job.progress, {"pct": 40})
    assert len(h.script.requests) == 4
    h.script.clock += timedelta(seconds=30)
    await h.call(job.progress, {"pct": 70})
    await h.wait_for_requests(5)
    assert h.script.sleeps == [timedelta(seconds=30)]


QUEUE_DRIVERS: Dict[str, QueueDriver] = {
    "queue_claim": _claim_driver(ITEM, 2, 1),
    "queue_claim_ambiguous": _claim_driver(ITEM, 2, 1),
    "queue_claim_conflict": _claim_driver("01M92T7720BGX9W5YKHYASCVFB", 2, 1),
    "queue_claim_exhausted": _no_job,
    "queue_claim_expired_lease": _claim_driver("01M92SFDB0BGX9W5YKNV8F7T47", 3, 2),
    "queue_complete": _complete,
    "queue_complete_500": _complete,
    "queue_complete_archive_503": _complete_archive_503,
    "queue_complete_lease_lost": _complete_lease_lost,
    "queue_dismiss": _dismiss,
    "queue_enqueue": _enqueue_ok,
    "queue_enqueue_ambiguous_absent": _enqueue_ok,
    "queue_enqueue_ambiguous_claimed": _enqueue_ok,
    "queue_enqueue_archive_503": _enqueue_archive_503,
    "queue_enqueue_payment_required": _enqueue_payment_required,
    "queue_enqueue_quota_exceeded": _enqueue_quota_exceeded,
    "queue_enqueue_too_large": _enqueue_too_large,
    "queue_extend": _extend,
    "queue_fail_dead_letter": _fail,
    "queue_fail_retry": _fail,
    "queue_job_data": _job_data,
    "queue_list_lane": _list_lane,
    "queue_list_not_modified": _list_not_modified,
    "queue_name_invalid": _name_invalid,
    "queue_payload_boundary": _payload_boundary,
    "queue_progress": _progress,
    "queue_progress_coalesced": _progress_coalesced,
    "queue_release": _release,
    "queue_sweep_expire": _sweep_expire,
    "queue_sweep_live_claim": _sweep_live_claim,
    "queue_sweep_recover": _sweep_recover,
    "queue_view_define": _enqueue_ok,
    "queue_view_get_existing": _enqueue_ok,
    "queue_view_migrate": _view_migrate,
    "queue_view_migrate_moved": _view_migrate_moved,
    "queue_view_mismatch": _view_mismatch,
    "queue_view_missing_no_define": _view_missing_no_define,
    "queue_views_disabled": _views_disabled,
    "queue_wait_changed": _no_job,
    "queue_wait_due": _no_job,
    "queue_wait_due_past": _no_job,
    "queue_wait_idle": _no_job,
    "queue_wait_payment_required": _wait_payment_required,
    "queue_wait_reset": _no_job,
    "queue_wait_unavailable": _wait_unavailable,
    "queue_work_page_2": _claim_driver("01M92T84BGBGX9W5YKXN3TXQDZ", 2, 1),
}

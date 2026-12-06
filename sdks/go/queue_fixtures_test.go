package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"
)

func init() {
	maps.Copy(fixtureRunners, queueFixtureRunners)
}

var queueFixtureRunners = map[string]func(t *testing.T, fx contractFixture){
	"queue_claim":                     runQueueClaim,
	"queue_claim_ambiguous":           runQueueClaimAmbiguous,
	"queue_claim_conflict":            runQueueClaimConflict,
	"queue_claim_exhausted":           runQueueWorkNoClaim,
	"queue_claim_expired_lease":       runQueueClaimExpiredLease,
	"queue_complete":                  runQueueComplete,
	"queue_complete_500":              runQueueComplete,
	"queue_complete_archive_503":      runQueueCompleteArchive503,
	"queue_complete_lease_lost":       runQueueCompleteLeaseLost,
	"queue_dismiss":                   runQueueDismiss,
	"queue_enqueue":                   runQueueEnqueue,
	"queue_enqueue_ambiguous_absent":  runQueueEnqueue,
	"queue_enqueue_ambiguous_claimed": runQueueEnqueue,
	"queue_enqueue_archive_503":       runQueueEnqueueArchive503,
	"queue_enqueue_payment_required":  runQueueEnqueueQuota(402),
	"queue_enqueue_quota_exceeded":    runQueueEnqueueQuota(429),
	"queue_enqueue_too_large":         runQueueEnqueueTooLarge,
	"queue_extend":                    runQueueExtend,
	"queue_fail_dead_letter":          runQueueFail,
	"queue_fail_retry":                runQueueFail,
	"queue_job_data":                  runQueueJobData,
	"queue_list_lane":                 runQueueListLane,
	"queue_list_not_modified":         runQueueListNotModified,
	"queue_name_invalid":              runQueueNameInvalid,
	"queue_payload_boundary":          runQueuePayloadBoundary,
	"queue_progress":                  runQueueProgress,
	"queue_progress_coalesced":        runQueueProgressCoalesced,
	"queue_release":                   runQueueRelease,
	"queue_sweep_expire":              runQueueSweep(1),
	"queue_sweep_live_claim":          runQueueSweep(0),
	"queue_sweep_recover":             runQueueSweep(1),
	"queue_view_define":               runQueueEnqueue,
	"queue_view_get_existing":         runQueueEnqueue,
	"queue_view_migrate":              runQueueViewMigrate,
	"queue_view_migrate_moved":        runQueueViewMigrateMoved,
	"queue_view_mismatch":             runQueueViewMismatch,
	"queue_view_missing_no_define":    runQueueViewMissingNoDefine,
	"queue_views_disabled":            runQueueViewsDisabled,
	"queue_wait_changed":              runQueueWorkNoClaim,
	"queue_wait_due":                  runQueueWorkNoClaim,
	"queue_wait_due_past":             runQueueWorkNoClaim,
	"queue_wait_idle":                 runQueueWorkNoClaim,
	"queue_wait_payment_required":     runQueueWaitPaymentRequired,
	"queue_wait_reset":                runQueueWorkNoClaim,
	"queue_wait_unavailable":          runQueueWaitUnavailable,
	"queue_work_page_2":               runQueueClaim,
}

// queueHarness serves a fixture's exchanges in order from an in-process
// transport and drives the queue's five seams from the fixture.
type queueHarness struct {
	t      *testing.T
	fx     contractFixture
	steps  []fixtureExchange
	client *Client

	mu           sync.Mutex
	now          time.Time
	sleeps       []time.Duration
	ids          []string
	next         int
	extra        int
	served       chan struct{}
	cancelOnLast context.CancelFunc
}

func parseFixtureTime(t *testing.T, s string) time.Time {
	t.Helper()
	at, err := time.Parse(time.RFC3339Nano, s)
	if err != nil {
		t.Fatalf("fixture time %q: %v", s, err)
	}
	return at
}

func newQueueHarness(t *testing.T, fx contractFixture, opts ...Option) *queueHarness {
	t.Helper()
	h := &queueHarness{t: t, fx: fx, steps: fx.steps(), ids: append([]string(nil), fx.IDs...), served: make(chan struct{})}
	if fx.Now != "" {
		h.now = parseFixtureTime(t, fx.Now)
	} else {
		h.now = time.Date(2026, 12, 5, 10, 0, 0, 0, time.UTC)
	}
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		h.mu.Lock()
		i := h.next
		h.next++
		if i >= len(h.steps) {
			h.extra++
			h.mu.Unlock()
			t.Errorf("%s: unexpected request %d: %s %s", fx.Name, i, r.Method, r.URL)
			return nil, errors.New("fixture: unexpected request")
		}
		step := h.steps[i]
		if step.Now != "" {
			h.now = parseFixtureTime(t, step.Now)
		}
		last := i == len(h.steps)-1
		cancel := h.cancelOnLast
		h.mu.Unlock()

		assertRequest(t, fmt.Sprintf("%s[%d]", fx.Name, i), step.Request, r, false)
		if last {
			defer close(h.served)
			if cancel != nil {
				cancel()
				return nil, context.Canceled
			}
		}
		if step.Response == nil {
			return nil, errors.New("fixture: connection reset")
		}
		return stubResponse(r, step.Response), nil
	})
	opts = append([]Option{WithHTTPClient(&http.Client{Transport: transport})}, opts...)
	h.client = New("test-api-key", stubBaseURL, opts...)
	if len(h.steps) == 0 {
		close(h.served)
	}
	return h
}

func (h *queueHarness) clock() time.Time {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.now
}

func (h *queueHarness) setClock(at time.Time) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.now = at
}

func (h *queueHarness) options() QueueOptions {
	return QueueOptions{
		Lanes: []string{"urgent", "default"},
		Clock: h.clock,
		Sleep: func(ctx context.Context, d time.Duration) error {
			h.mu.Lock()
			h.sleeps = append(h.sleeps, d)
			h.now = h.now.Add(d)
			h.mu.Unlock()
			return ctx.Err()
		},
		NewID: func() string {
			h.mu.Lock()
			defer h.mu.Unlock()
			if len(h.ids) == 0 {
				h.t.Errorf("%s: the SDK asked for more ids than the fixture lists", h.fx.Name)
				return ""
			}
			id := h.ids[0]
			h.ids = h.ids[1:]
			return id
		},
		StartOffset: func(int) int { return 0 },
		Random:      func() float64 { return 0 },
	}
}

func (h *queueHarness) queue(mutate ...func(*QueueOptions)) *Queue {
	h.t.Helper()
	opts := h.options()
	for _, m := range mutate {
		m(&opts)
	}
	q, err := h.client.Queue("triage", opts)
	if err != nil {
		h.t.Fatalf("Queue: %v", err)
	}
	return q
}

func (h *queueHarness) waitServed() {
	select {
	case <-h.served:
	case <-time.After(5 * time.Second):
		h.t.Errorf("%s: timed out waiting for the last exchange", h.fx.Name)
	}
}

// finish asserts every exchange was served, none past the last, and the
// recorded sleeps.
func (h *queueHarness) finish(sleeps ...time.Duration) {
	h.t.Helper()
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.next < len(h.steps) {
		h.t.Errorf("%s: served %d of %d exchanges", h.fx.Name, h.next, len(h.steps))
	}
	if h.extra > 0 {
		h.t.Errorf("%s: %d requests past the last exchange", h.fx.Name, h.extra)
	}
	if len(sleeps) == 0 {
		sleeps = nil
	}
	if !reflect.DeepEqual(h.sleeps, sleeps) {
		h.t.Errorf("%s: recorded sleeps %v, want %v", h.fx.Name, h.sleeps, sleeps)
	}
}

// work runs Work as worker-1. With fn, fn gets the first job; the call is
// cancelled once fn returns and the last exchange was served. Without fn,
// the call is cancelled as the last exchange is served and no job may be
// yielded.
func (h *queueHarness) work(q *Queue, fn func(ctx context.Context, job *Job)) error {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if fn == nil {
		h.mu.Lock()
		h.cancelOnLast = cancel
		h.mu.Unlock()
	}
	jobs := 0
	err := q.Work(ctx, WorkOptions{Worker: "worker-1"}, func(job *Job) error {
		jobs++
		if fn == nil || jobs > 1 {
			h.t.Errorf("%s: unexpected job %s", h.fx.Name, job.ID)
		} else {
			fn(context.Background(), job)
		}
		h.waitServed()
		cancel()
		return nil
	})
	if fn != nil && jobs == 0 {
		h.t.Errorf("%s: no job yielded (Work returned %v)", h.fx.Name, err)
	}
	return err
}

func expectCanceled(t *testing.T, err error) {
	t.Helper()
	if !errors.Is(err, context.Canceled) {
		t.Errorf("Work returned %v, want context.Canceled", err)
	}
}

func standardItem() NewItem {
	rank := 42
	return NewItem{Lane: "urgent", Rank: &rank, Ref: "doc:4711", Data: map[string]any{"subject": "Refund request"}}
}

func assertEnqueued(t *testing.T, fx contractFixture, got *Enqueued, err error) {
	t.Helper()
	if err != nil {
		t.Fatalf("Enqueue: %v", err)
	}
	if got.ID != fx.IDs[0] || got.Version != 1 {
		t.Errorf("Enqueue = %+v, want {%s 1}", got, fx.IDs[0])
	}
}

func runQueueEnqueue(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	got, err := h.queue().Enqueue(context.Background(), standardItem())
	assertEnqueued(t, fx, got, err)
	h.finish()
}

func runQueueEnqueueArchive503(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	got, err := h.queue().Enqueue(context.Background(), standardItem())
	assertEnqueued(t, fx, got, err)
	h.finish(time.Second)
}

func runQueuePayloadBoundary(t *testing.T, fx contractFixture) {
	var sent struct {
		Payload struct {
			Data map[string]any `json:"data"`
		} `json:"payload"`
	}
	if err := json.Unmarshal(fx.Exchanges[1].Request.Body, &sent); err != nil {
		t.Fatalf("fixture body: %v", err)
	}
	h := newQueueHarness(t, fx)
	got, err := h.queue().Enqueue(context.Background(), NewItem{Lane: "urgent", Data: sent.Payload.Data})
	assertEnqueued(t, fx, got, err)
	h.finish()
}

func runQueueEnqueueQuota(status int) func(t *testing.T, fx contractFixture) {
	return func(t *testing.T, fx contractFixture) {
		h := newQueueHarness(t, fx)
		_, err := h.queue().Enqueue(context.Background(), standardItem())
		var quota *QuotaExceededError
		if !errors.As(err, &quota) || quota.Status != status {
			t.Errorf("Enqueue error %v, want QuotaExceeded %d", err, status)
		}
		h.finish()
	}
}

func runQueueEnqueueTooLarge(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	_, err := h.queue().Enqueue(context.Background(), NewItem{Lane: "urgent", Data: map[string]any{"blob": strings.Repeat("x", 3994)}})
	var tooLarge *PayloadTooLargeError
	if !errors.As(err, &tooLarge) || tooLarge.Bytes != 4097 || tooLarge.Limit != 4096 {
		t.Fatalf("Enqueue error %v, want PayloadTooLarge 4097", err)
	}
	if !strings.Contains(err.Error(), "ref") {
		t.Errorf("message %q does not name ref", err)
	}
	h.finish()
}

func runQueueNameInvalid(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	_, err := h.client.Queue("Triage-1", h.options())
	var invalid *InvalidQueueInputError
	if !errors.As(err, &invalid) || invalid.Field != "name" {
		t.Errorf("Queue error %v, want InvalidQueueInput name", err)
	}
	h.finish()
}

func runQueueViewsDisabled(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	_, err := h.queue().Enqueue(context.Background(), standardItem())
	var disabled *ViewsDisabledError
	if !errors.As(err, &disabled) {
		t.Errorf("Enqueue error %v, want ViewsDisabled", err)
	}
	h.finish()
}

func runQueueViewMissingNoDefine(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	q := h.queue(func(o *QueueOptions) { o.NoDefineView = true })
	_, err := q.Enqueue(context.Background(), standardItem())
	var missing *ViewNotDefinedError
	if !errors.As(err, &missing) {
		t.Errorf("Enqueue error %v, want ViewNotDefined", err)
	}
	h.finish()
}

func expectMismatch(t *testing.T, err error, generation int64) {
	t.Helper()
	var mismatch *QueueDefinitionMismatchError
	if !errors.As(err, &mismatch) || mismatch.StoredGeneration != generation {
		t.Errorf("error %v, want QueueDefinitionMismatch at generation %d", err, generation)
	}
}

func runQueueViewMismatch(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	_, err := h.queue().Enqueue(context.Background(), standardItem())
	expectMismatch(t, err, 2)
	h.finish()
}

func runQueueViewMigrate(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	view, err := h.queue().MigrateView(context.Background(), 3)
	if err != nil {
		t.Fatalf("MigrateView: %v", err)
	}
	if view.Generation != 4 {
		t.Errorf("generation %d, want 4", view.Generation)
	}
	h.finish()
}

func runQueueViewMigrateMoved(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	_, err := h.queue().MigrateView(context.Background(), 3)
	expectMismatch(t, err, 4)
	h.finish()
}

func runQueueListLane(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	page, err := h.queue().List(context.Background(), ListOptions{Lane: "urgent"})
	if err != nil {
		t.Fatalf("List: %v", err)
	}
	if len(page.Rows) != 2 || page.Next != nil || page.Revision != 6 || page.ETag != fx.Response.Headers["ETag"] {
		t.Fatalf("unexpected page %+v", page)
	}
	first, held := page.Rows[0], page.Rows[1]
	if first.ID != "01M92T1Q90BGX9W5YK2AM210VV" || first.Status != "enqueued" || first.Seq != 1 || first.Rank != 500000000 || first.Ref != "doc:4711" || first.Worker != "" {
		t.Errorf("unexpected first row %+v", first)
	}
	if held.Status != "claimed" || held.Seq != 2 || held.Attempts != 1 || held.Worker != "worker-0" || !held.LeaseUntil.Equal(parseFixtureTime(t, "2026-12-05T10:04:00.000Z")) {
		t.Errorf("unexpected held row %+v", held)
	}
	h.finish()
}

func runQueueListNotModified(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	page, err := h.queue().List(context.Background(), ListOptions{Lane: "urgent", IfNoneMatch: fx.Request.Headers["If-None-Match"]})
	if page != nil {
		t.Errorf("expected no page on 304, got %+v", page)
	}
	assertNotModified(t, err, fx.Response.Headers["ETag"])
	h.finish()
}

func runQueueDismiss(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	q := h.queue()
	page, err := q.List(context.Background(), ListOptions{Lane: "urgent"})
	if err != nil {
		t.Fatalf("List: %v", err)
	}
	if err := q.Dismiss(context.Background(), page.Rows[0], DismissOptions{Reason: "duplicate"}); err != nil {
		t.Errorf("Dismiss: %v", err)
	}
	h.finish()
}

func runQueueSweep(expired int) func(t *testing.T, fx contractFixture) {
	return func(t *testing.T, fx contractFixture) {
		h := newQueueHarness(t, fx)
		got, err := h.queue().Sweep(context.Background())
		if err != nil {
			t.Fatalf("Sweep: %v", err)
		}
		if got.Expired != expired {
			t.Errorf("expired %d, want %d", got.Expired, expired)
		}
		h.finish()
	}
}

func claimedJobCheck(t *testing.T, version int64, attempt int) func(context.Context, *Job) {
	return func(_ context.Context, job *Job) {
		if job.Version() != version || job.Attempt != attempt || job.Worker != "worker-1" {
			t.Errorf("job %s version %d attempt %d, want %d %d", job.ID, job.Version(), job.Attempt, version, attempt)
		}
	}
}

func runQueueClaim(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), claimedJobCheck(t, 2, 1)))
	h.finish()
}

func runQueueClaimAmbiguous(t *testing.T, fx contractFixture) {
	runQueueClaim(t, fx)
}

func runQueueClaimConflict(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		claimedJobCheck(t, 2, 1)(ctx, job)
		if job.ID != "01M92T7720BGX9W5YKHYASCVFB" {
			t.Errorf("claimed %s, want row 2", job.ID)
		}
	}))
	h.finish()
}

func runQueueClaimExpiredLease(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), claimedJobCheck(t, 3, 2)))
	h.finish()
}

func runQueueWorkNoClaim(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), nil))
	h.finish()
}

func runQueueWaitUnavailable(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), nil))
	h.finish(2 * time.Second)
}

func runQueueWaitPaymentRequired(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	q := h.queue()
	err := q.Work(context.Background(), WorkOptions{Worker: "worker-1"}, func(job *Job) error {
		t.Errorf("unexpected job %s", job.ID)
		return nil
	})
	var quota *QuotaExceededError
	if !errors.As(err, &quota) || quota.Status != 402 {
		t.Errorf("Work returned %v, want QuotaExceeded 402", err)
	}
	h.finish()
}

func runQueueJobData(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		for range 2 {
			data, err := job.Data(ctx)
			if err != nil {
				t.Fatalf("Data: %v", err)
			}
			if !reflect.DeepEqual(data, map[string]any{"subject": "Refund request"}) {
				t.Errorf("Data = %v", data)
			}
		}
	}))
	h.finish()
}

func runQueueComplete(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Complete(ctx, CompleteOptions{Ref: "reply:9f2c"}); err != nil {
			t.Errorf("Complete: %v", err)
		}
		if job.Held() || job.Version() != 3 {
			t.Errorf("after Complete held=%t version=%d", job.Held(), job.Version())
		}
	}))
	h.finish()
}

func runQueueCompleteArchive503(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Complete(ctx, CompleteOptions{Ref: "reply:9f2c"}); err != nil {
			t.Errorf("Complete: %v", err)
		}
	}))
	h.finish(30 * time.Second)
}

func runQueueCompleteLeaseLost(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		err := job.Complete(ctx, CompleteOptions{Ref: "reply:9f2c"})
		var lost *LeaseLostError
		if !errors.As(err, &lost) || lost.ID != job.ID {
			t.Errorf("Complete error %v, want LeaseLost %s", err, job.ID)
		}
	}))
	h.finish()
}

func runQueueFail(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Fail(ctx, FailOptions{Reason: "upstream timeout"}); err != nil {
			t.Errorf("Fail: %v", err)
		}
	}))
	h.finish()
}

func runQueueRelease(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Release(ctx); err != nil {
			t.Errorf("Release: %v", err)
		}
	}))
	h.finish()
}

func runQueueExtend(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		h.setClock(parseFixtureTime(t, fx.Exchanges[3].Now))
		if err := job.Extend(ctx, ExtendOptions{}); err != nil {
			t.Errorf("Extend: %v", err)
		}
		if job.Version() != 3 {
			t.Errorf("version %d after extend, want 3", job.Version())
		}
	}))
	h.finish()
}

func runQueueProgress(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Progress(ctx, map[string]any{"pct": 40}); err != nil {
			t.Errorf("Progress: %v", err)
		}
	}))
	h.finish()
}

func runQueueProgressCoalesced(t *testing.T, fx contractFixture) {
	h := newQueueHarness(t, fx)
	expectCanceled(t, h.work(h.queue(), func(ctx context.Context, job *Job) {
		if err := job.Progress(ctx, map[string]any{"pct": 40}); err != nil {
			t.Errorf("Progress: %v", err)
		}
		h.setClock(h.clock().Add(30 * time.Second))
		if err := job.Progress(ctx, map[string]any{"pct": 70}); err != nil {
			t.Errorf("Progress: %v", err)
		}
	}))
	h.finish(30 * time.Second)
}

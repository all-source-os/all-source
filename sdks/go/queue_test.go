package allsource

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"
	"unicode/utf8"
)

var unitEpoch = time.Date(2026, 12, 5, 10, 0, 0, 0, time.UTC)

type unitReq struct {
	Method string
	Path   string
	Query  url.Values
	Header http.Header
	Body   map[string]any
	Ctx    context.Context
}

func (r unitReq) eventType() string {
	s, _ := r.Body["event_type"].(string)
	return s
}

func (r unitReq) payload() map[string]any {
	p, _ := r.Body["payload"].(map[string]any)
	return p
}

// unitStub is a scripted in-process Core: route answers each request, and
// every request is recorded.
type unitStub struct {
	t      *testing.T
	mu     sync.Mutex
	reqs   []unitReq
	now    time.Time
	sleeps []time.Duration
	cancel context.CancelFunc
	route  func(u *unitStub, r unitReq) (*fixtureResponse, error)
	client *Client
}

func newUnitStub(t *testing.T, route func(u *unitStub, r unitReq) (*fixtureResponse, error), opts ...Option) *unitStub {
	u := &unitStub{t: t, now: unitEpoch, route: route}
	transport := stubTransport(func(r *http.Request) (*http.Response, error) {
		req := unitReq{Method: r.Method, Path: r.URL.Path, Query: r.URL.Query(), Header: r.Header, Ctx: r.Context()}
		if r.Body != nil {
			var body map[string]any
			if json.NewDecoder(r.Body).Decode(&body) == nil {
				req.Body = body
			}
		}
		u.mu.Lock()
		u.reqs = append(u.reqs, req)
		u.mu.Unlock()
		resp, err := u.route(u, req)
		if err != nil {
			return nil, err
		}
		return stubResponse(r, resp), nil
	})
	opts = append([]Option{WithHTTPClient(&http.Client{Transport: transport})}, opts...)
	u.client = New("test-api-key", stubBaseURL, opts...)
	return u
}

func (u *unitStub) clock() time.Time {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.now
}

func (u *unitStub) advance(d time.Duration) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.now = u.now.Add(d)
}

func (u *unitStub) queue(mutate ...func(*QueueOptions)) *Queue {
	u.t.Helper()
	opts := QueueOptions{
		Lanes: []string{"urgent", "default"},
		Clock: u.clock,
		Sleep: func(ctx context.Context, d time.Duration) error {
			u.mu.Lock()
			u.sleeps = append(u.sleeps, d)
			u.now = u.now.Add(d)
			u.mu.Unlock()
			return ctx.Err()
		},
		StartOffset: func(int) int { return 0 },
		Random:      func() float64 { return 0 },
	}
	for _, m := range mutate {
		m(&opts)
	}
	q, err := u.client.Queue("triage", opts)
	if err != nil {
		u.t.Fatalf("Queue: %v", err)
	}
	return q
}

// stop cancels the running Work call and fails the request that asked.
func (u *unitStub) stop() (*fixtureResponse, error) {
	u.mu.Lock()
	cancel := u.cancel
	u.mu.Unlock()
	if cancel != nil {
		cancel()
	}
	return nil, context.Canceled
}

func (u *unitStub) requests(match func(unitReq) bool) []unitReq {
	u.mu.Lock()
	defer u.mu.Unlock()
	var out []unitReq
	for _, r := range u.reqs {
		if match == nil || match(r) {
			out = append(out, r)
		}
	}
	return out
}

func (u *unitStub) work(q *Queue, handler func(ctx context.Context, job *Job) error) error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	u.mu.Lock()
	u.cancel = cancel
	u.mu.Unlock()
	return q.Work(ctx, WorkOptions{Worker: "worker-1"}, func(job *Job) error {
		if handler == nil {
			u.t.Errorf("unexpected job %s", job.ID)
			cancel()
			return nil
		}
		err := handler(context.Background(), job)
		cancel()
		return err
	})
}

func jsonOK(body any) *fixtureResponse {
	return jsonStatus(http.StatusOK, body, nil)
}

func jsonStatus(status int, body any, headers map[string]string) *fixtureResponse {
	var raw json.RawMessage
	if body != nil {
		raw, _ = json.Marshal(body)
	}
	return &fixtureResponse{Status: status, Headers: headers, Body: raw}
}

func unitID(n byte) string {
	return encodeULID(uint64(unitEpoch.UnixMilli()), [10]byte{9: n})
}

func unitRow(lane string, n byte, state map[string]any) map[string]any {
	st := map[string]any{"lane": lane, "rank": "500000000", "status": "enqueued", "seq": 1, "attempts": 0, "expires_at": "2026-12-19T10:00:00.000Z"}
	for k, v := range state {
		if v == nil {
			delete(st, k)
			continue
		}
		st[k] = v
	}
	return map[string]any{"key": lane + ":500000000:queue:triage:item:" + unitID(n), "state": st, "version": 1}
}

func unitPage(rows ...map[string]any) *fixtureResponse {
	if rows == nil {
		rows = []map[string]any{}
	}
	return jsonOK(map[string]any{"view": "queue_triage", "rows": rows, "next": nil, "revision": 7, "generation": 1, "ready": true})
}

func unitViewInfo() *fixtureResponse {
	def, _ := encodeJSON(queueDefinition("triage"))
	return jsonOK(map[string]any{"view": "queue_triage", "definition": json.RawMessage(def), "generation": 1, "revision": 7, "ready": true})
}

func isViewInfo(r unitReq) bool {
	return r.Method == http.MethodGet && r.Path == "/api/v1/views/queue_triage"
}
func isPage(lane string) func(unitReq) bool {
	return func(r unitReq) bool {
		return r.Path == "/api/v1/views/queue_triage/entities" && r.Query.Get("prefix") == lane+":"
	}
}
func isChanges(r unitReq) bool { return r.Path == "/api/v1/views/queue_triage/changes" }
func isAppend(state string) func(unitReq) bool {
	return func(r unitReq) bool {
		return r.Method == http.MethodPost && r.Path == "/api/v1/events" && (state == "" || r.eventType() == "queue.triage.item."+state)
	}
}
func isProgress(r unitReq) bool {
	return r.Method == http.MethodPost && r.eventType() == "queue.triage.progress.reported"
}
func isEventQuery(r unitReq) bool { return r.Path == "/api/v1/events/query" }

func ack(version int64) *fixtureResponse {
	return jsonOK(map[string]any{"event_id": "e", "timestamp": "2026-12-05T10:00:00.000Z", "version": version})
}

var versionConflict = jsonStatus(http.StatusConflict, map[string]any{"error": "version_conflict", "expected_version": 1, "current_version": 2}, nil)

// claimRoute serves view info, one claimable urgent row, and acks writes at
// the seq they carry.
func claimRoute(u *unitStub, r unitReq) (*fixtureResponse, error) {
	switch {
	case isViewInfo(r):
		return unitViewInfo(), nil
	case isPage("urgent")(r):
		return unitPage(unitRow("urgent", 1, nil)), nil
	case isPage("default")(r):
		return unitPage(), nil
	case r.Method == http.MethodPost:
		seq, _ := jsonInt(r.payload()["seq"])
		return ack(seq), nil
	}
	return nil, errors.New("unrouted " + r.Path)
}

func TestQueueRequestsBypassRetryAndBreaker(t *testing.T) {
	t.Run("twenty claim 409s", func(t *testing.T) {
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			switch {
			case isViewInfo(r):
				return unitViewInfo(), nil
			case isPage("urgent")(r):
				var rows []map[string]any
				for n := range 20 {
					rows = append(rows, unitRow("urgent", byte(n+1), nil))
				}
				return unitPage(rows...), nil
			case isAppend(stateClaimed)(r):
				return versionConflict, nil
			case isPage("default")(r):
				return u.stop()
			}
			return nil, errors.New("unrouted")
		}, fastRetry(), WithCircuitBreaker(1, time.Hour))
		expectCanceled(t, u.work(u.queue(), nil))
		claims := u.requests(isAppend(stateClaimed))
		if len(claims) != 20 {
			t.Fatalf("%d claim requests, want 20 (one per row, none retried)", len(claims))
		}
		seen := map[string]bool{}
		for _, c := range claims {
			seen[c.Body["entity_id"].(string)] = true
		}
		if len(seen) != 20 {
			t.Errorf("claims hit %d distinct items, want 20", len(seen))
		}
		if len(u.requests(isPage("default"))) != 1 {
			t.Error("the request after twenty 409s was not sent")
		}
	})

	t.Run("ten 503 or no-answer refusals", func(t *testing.T) {
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			switch {
			case isViewInfo(r):
				return unitViewInfo(), nil
			case isPage("urgent")(r), isPage("default")(r):
				return unitPage(), nil
			case isChanges(r):
				n := len(u.requests(isChanges))
				switch {
				case n > 10:
					return u.stop()
				case n%2 == 0:
					return nil, errors.New("connection reset")
				default:
					return jsonStatus(http.StatusServiceUnavailable, map[string]any{"error": "core_unavailable"}, map[string]string{"Retry-After": "1"}), nil
				}
			}
			return nil, errors.New("unrouted")
		}, fastRetry(), WithCircuitBreaker(1, time.Hour))
		expectCanceled(t, u.work(u.queue(), nil))
		if got := len(u.requests(isChanges)); got != 11 {
			t.Errorf("%d changes requests, want 11 (10 refused, then the next one sent)", got)
		}
		if len(u.sleeps) != 5 {
			t.Errorf("recorded sleeps %v, want five Retry-After sleeps", u.sleeps)
		}
	})
}

func TestTruncateReasonCutsAtUTF8Boundary(t *testing.T) {
	cases := map[string]int{
		strings.Repeat("a", 1023) + "é": 1023,
		strings.Repeat("é", 600):        1024,
		strings.Repeat("a", 1022) + "🚀": 1022,
		"short":                         5,
	}
	for in, want := range cases {
		got := truncateReason(in)
		if len(got) != want || !utf8.ValidString(got) || !strings.HasPrefix(in, got) {
			t.Errorf("truncateReason(%d bytes) = %d bytes, want %d", len(in), len(got), want)
		}
	}
}

func TestFailSendsTruncatedReason(t *testing.T) {
	u := newUnitStub(t, claimRoute)
	reason := strings.Repeat("a", 1023) + "é" + strings.Repeat("b", 100)
	err := u.work(u.queue(), func(ctx context.Context, job *Job) error {
		return job.Fail(ctx, FailOptions{Reason: reason})
	})
	expectCanceled(t, err)
	sent := u.requests(isAppend(stateRetryScheduled))
	if len(sent) != 1 {
		t.Fatalf("%d retry_scheduled appends, want 1", len(sent))
	}
	if got := sent[0].payload()["reason"].(string); got != strings.Repeat("a", 1023) {
		t.Errorf("reason sent is %d bytes, want the 1,023-byte prefix", len(got))
	}
}

func TestProgressCoalescing(t *testing.T) {
	t.Run("latest pending value is sent at the window's end", func(t *testing.T) {
		u := newUnitStub(t, claimRoute)
		release := make(chan struct{})
		q := u.queue(func(o *QueueOptions) {
			o.Sleep = func(ctx context.Context, d time.Duration) error {
				u.mu.Lock()
				u.sleeps = append(u.sleeps, d)
				u.mu.Unlock()
				select {
				case <-release:
				case <-ctx.Done():
					return ctx.Err()
				}
				u.advance(d)
				return nil
			}
		})
		expectCanceled(t, u.work(q, func(ctx context.Context, job *Job) error {
			for i, step := range []time.Duration{0, 30 * time.Second, 10 * time.Second} {
				u.advance(step)
				if err := job.Progress(ctx, map[string]any{"n": i}); err != nil {
					t.Errorf("Progress: %v", err)
				}
			}
			close(release)
			deadline := time.Now().Add(2 * time.Second)
			for len(u.requests(isProgress)) < 2 && time.Now().Before(deadline) {
				time.Sleep(time.Millisecond)
			}
			return nil
		}))
		var sent []any
		for _, r := range u.requests(isProgress) {
			sent = append(sent, r.payload()["data"].(map[string]any)["n"])
			if _, conditional := r.Body["expected_version"]; conditional {
				t.Error("progress must be unconditional")
			}
		}
		if !reflect.DeepEqual(sent, []any{float64(0), float64(2)}) {
			t.Errorf("progress sent %v, want [0 2]", sent)
		}
		u.mu.Lock()
		sleeps := u.sleeps
		u.mu.Unlock()
		if len(sleeps) != 1 || (sleeps[0] != 20*time.Second && sleeps[0] != 30*time.Second) {
			t.Errorf("sleeps %v, want one sleep to the end of the window", sleeps)
		}
	})

	t.Run("complete discards the pending value", func(t *testing.T) {
		u := newUnitStub(t, claimRoute)
		q := u.queue(func(o *QueueOptions) {
			o.Sleep = func(ctx context.Context, _ time.Duration) error {
				<-ctx.Done()
				return ctx.Err()
			}
		})
		expectCanceled(t, u.work(q, func(ctx context.Context, job *Job) error {
			_ = job.Progress(ctx, map[string]any{"n": 1})
			u.advance(5 * time.Second)
			_ = job.Progress(ctx, map[string]any{"n": 2})
			return job.Complete(ctx, CompleteOptions{})
		}))
		if got := len(u.requests(isProgress)); got != 1 {
			t.Errorf("%d progress appends, want 1", got)
		}
	})
}

func TestAutoExtendOverScriptedClock(t *testing.T) {
	u := newUnitStub(t, claimRoute)
	q := u.queue()
	q.extendTick = time.Millisecond
	extends := func() []unitReq {
		return u.requests(func(r unitReq) bool {
			return isAppend(stateClaimed)(r) && r.payload()["seq"] != float64(2)
		})
	}
	waitFor := func(n int) {
		deadline := time.Now().Add(2 * time.Second)
		for len(extends()) < n && time.Now().Before(deadline) {
			time.Sleep(time.Millisecond)
		}
		time.Sleep(20 * time.Millisecond)
	}
	expectCanceled(t, u.work(q, func(ctx context.Context, job *Job) error {
		time.Sleep(20 * time.Millisecond)
		if len(extends()) != 0 {
			t.Error("extended before lease/2")
		}
		u.advance(150 * time.Second)
		waitFor(1)
		if got := len(extends()); got != 1 {
			t.Fatalf("%d extends at lease/2, want 1", got)
		}
		u.advance(149 * time.Second)
		time.Sleep(20 * time.Millisecond)
		if got := len(extends()); got != 1 {
			t.Errorf("%d extends inside the next half lease, want 1", got)
		}
		u.advance(time.Second)
		waitFor(2)
		if got := len(extends()); got != 2 {
			t.Errorf("%d extends after a second half lease, want 2", got)
		}
		return nil
	}))
	all := extends()
	if len(all) < 2 {
		return
	}
	first, second := all[0].payload(), all[1].payload()
	if first["attempt"] != float64(1) || first["seq"] != float64(3) || first["lease_until"] != "2026-12-05T10:07:30.000Z" {
		t.Errorf("first extend %v", first)
	}
	if second["seq"] != float64(4) || all[1].Body["expected_version"] != float64(3) {
		t.Errorf("second extend %v", all[1].Body)
	}
}

func TestWorkNeverMigratesView(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		if isViewInfo(r) {
			return jsonOK(map[string]any{"view": "queue_triage", "definition": map[string]any{"key": "{entity_id}"}, "generation": 7}), nil
		}
		return nil, errors.New("unexpected " + r.Method + " " + r.Path)
	})
	err := u.work(u.queue(), nil)
	expectMismatch(t, err, 7)
	if reqs := u.requests(nil); len(reqs) != 1 || reqs[0].Method != http.MethodGet {
		t.Errorf("requests %v, want the one view-info GET and no PUT", reqs)
	}
}

func agedRoute(newest map[string]any, retryAnswer *fixtureResponse) func(u *unitStub, r unitReq) (*fixtureResponse, error) {
	return func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch {
		case isPage("urgent")(r):
			return unitPage(), nil
		case isPage("default")(r):
			return unitPage(unitRow("default", 1, map[string]any{"status": "released", "seq": 3, "expires_at": "2026-12-05T09:00:00.000Z"})), nil
		case isAppend(stateExpired)(r):
			if len(u.requests(isAppend(stateExpired))) == 1 {
				return versionConflict, nil
			}
			return retryAnswer, nil
		case isEventQuery(r):
			return jsonOK(map[string]any{"events": []any{newest}, "count": 1}), nil
		}
		return nil, errors.New("unrouted")
	}
}

func TestSweepRecoveryLimits(t *testing.T) {
	cases := []struct {
		name    string
		newest  map[string]any
		answer  *fixtureResponse
		appends int
		expired int
	}{
		{"newest terminal", map[string]any{"event_type": "queue.triage.item.completed", "payload": map[string]any{}, "version": 4}, ack(5), 1, 0},
		{"newest foreign", map[string]any{"event_type": "billing.charge", "payload": map[string]any{}, "version": 4}, ack(5), 1, 0},
		{"newest written by an SDK", map[string]any{"event_type": "queue.triage.item.released", "payload": map[string]any{"seq": 4}, "version": 4}, ack(5), 1, 0},
		{"second 409 is final", map[string]any{"event_type": "queue.triage.item.released", "payload": map[string]any{}, "version": 4}, versionConflict, 2, 0},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			u := newUnitStub(t, agedRoute(tc.newest, tc.answer))
			got, err := u.queue().Sweep(context.Background())
			if err != nil {
				t.Fatalf("Sweep: %v", err)
			}
			if got.Expired != tc.expired {
				t.Errorf("expired %d, want %d", got.Expired, tc.expired)
			}
			if n := len(u.requests(isAppend(stateExpired))); n != tc.appends {
				t.Errorf("%d expired appends, want %d", n, tc.appends)
			}
			if n := len(u.requests(isEventQuery)); n != 1 {
				t.Errorf("%d recovery reads, want 1", n)
			}
		})
	}
}

func TestSweepSkipsLiveAndYoungRows(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch {
		case isPage("urgent")(r):
			return unitPage(
				unitRow("urgent", 1, nil),
				unitRow("urgent", 2, map[string]any{"status": "claimed", "worker": "w", "lease_until": "2026-12-05T10:04:00.000Z", "expires_at": "2026-12-05T09:00:00.000Z"}),
			), nil
		case isPage("default")(r):
			return unitPage(), nil
		}
		return nil, errors.New("unexpected " + r.Method + " " + r.Path)
	})
	got, err := u.queue().Sweep(context.Background())
	if err != nil || got.Expired != 0 {
		t.Fatalf("Sweep = %+v, %v", got, err)
	}
	if n := len(u.requests(isAppend(""))); n != 0 {
		t.Errorf("%d appends, want none", n)
	}
}

func TestAmbiguousClaimByAnotherWorkerIsSkipped(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch {
		case isViewInfo(r):
			return unitViewInfo(), nil
		case isPage("urgent")(r):
			return unitPage(unitRow("urgent", 1, nil)), nil
		case isAppend(stateClaimed)(r):
			return jsonStatus(http.StatusServiceUnavailable, nil, nil), nil
		case isEventQuery(r):
			if r.Header.Get("X-Consistency") != "strong" {
				t.Error("ambiguous-outcome read without X-Consistency: strong")
			}
			return jsonOK(map[string]any{"events": []any{map[string]any{
				"event_type": "queue.triage.item.claimed", "version": 2,
				"payload": map[string]any{"seq": 2, "worker": "worker-9", "lease_until": "2026-12-05T10:05:00.000Z"},
			}}}), nil
		case isPage("default")(r):
			return u.stop()
		}
		return nil, errors.New("unrouted")
	})
	expectCanceled(t, u.work(u.queue(), nil))
	if n := len(u.requests(isAppend(""))); n != 1 {
		t.Errorf("%d appends, want 1 (no second append after another worker's claim)", n)
	}
}

func TestClaimRules(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch {
		case isViewInfo(r):
			return unitViewInfo(), nil
		case isPage("urgent")(r):
			return unitPage(
				unitRow("urgent", 1, map[string]any{"status": "claimed", "worker": "w", "attempts": 5, "lease_until": "2026-12-05T10:04:00.000Z"}),
				unitRow("urgent", 2, map[string]any{"status": "retry_scheduled", "not_before": "2026-12-05T10:01:00.000Z"}),
				unitRow("urgent", 3, map[string]any{"seq": nil}),
				unitRow("urgent", 4, map[string]any{"seq": "1"}),
				unitRow("urgent", 5, map[string]any{"status": "claimed", "worker": "w", "attempts": 4, "lease_until": "2026-12-05T09:50:00.000Z"}),
			), nil
		case isAppend("")(r):
			return versionConflict, nil
		case isPage("default")(r):
			return u.stop()
		}
		return nil, errors.New("unrouted")
	})
	expectCanceled(t, u.work(u.queue(), nil))
	appends := u.requests(isAppend(""))
	if len(appends) != 1 {
		t.Fatalf("%d appends, want only the claim of the lapsed row", len(appends))
	}
	p := appends[0].payload()
	if appends[0].eventType() != "queue.triage.item.claimed" || appends[0].Body["entity_id"] != "queue:triage:item:"+unitID(5) || p["attempt"] != float64(5) {
		t.Errorf("unexpected append %v", appends[0].Body)
	}
}

func TestEnqueueInputRefusedBeforeAnyRequest(t *testing.T) {
	big := 1_000_000_000
	cases := map[string]struct {
		item  NewItem
		newID func() string
		field string
	}{
		"lane not listed": {NewItem{Lane: "bulk"}, nil, "lane"},
		"rank too high":   {NewItem{Rank: &big}, nil, "rank"},
		"ref too long":    {NewItem{Ref: strings.Repeat("r", 257)}, nil, "ref"},
		"id not a ULID":   {NewItem{}, func() string { return "item-1" }, "id"},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			u := newUnitStub(t, func(*unitStub, unitReq) (*fixtureResponse, error) { return nil, errors.New("no request expected") })
			q := u.queue(func(o *QueueOptions) { o.NewID = tc.newID })
			_, err := q.Enqueue(context.Background(), tc.item)
			var invalid *InvalidQueueInputError
			if !errors.As(err, &invalid) || invalid.Field != tc.field {
				t.Errorf("Enqueue error %v, want InvalidQueueInput %s", err, tc.field)
			}
			if n := len(u.requests(nil)); n != 0 {
				t.Errorf("%d requests sent", n)
			}
		})
	}
}

func TestJobWritesAfterLosingTheItemSendNothing(t *testing.T) {
	t.Run("extend after a 409", func(t *testing.T) {
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			if isAppend(stateCompleted)(r) {
				return versionConflict, nil
			}
			return claimRoute(u, r)
		})
		expectCanceled(t, u.work(u.queue(), func(ctx context.Context, job *Job) error {
			var lost *LeaseLostError
			if err := job.Complete(ctx, CompleteOptions{}); !errors.As(err, &lost) {
				t.Errorf("Complete error %v, want LeaseLost", err)
			}
			before := len(u.requests(nil))
			u.advance(time.Hour)
			if err := job.Extend(ctx, ExtendOptions{}); !errors.As(err, &lost) {
				t.Errorf("Extend error %v, want LeaseLost", err)
			}
			if err := job.Progress(ctx, map[string]any{"n": 1}); !errors.As(err, &lost) {
				t.Errorf("Progress error %v, want LeaseLost", err)
			}
			if after := len(u.requests(nil)); after != before {
				t.Errorf("%d requests after the lease was lost", after-before)
			}
			return nil
		}))
	})

	t.Run("release after complete", func(t *testing.T) {
		u := newUnitStub(t, claimRoute)
		expectCanceled(t, u.work(u.queue(), func(ctx context.Context, job *Job) error {
			if err := job.Complete(ctx, CompleteOptions{Ref: "r"}); err != nil {
				t.Fatalf("Complete: %v", err)
			}
			before := len(u.requests(nil))
			var lost *LeaseLostError
			if err := job.Release(ctx); !errors.As(err, &lost) {
				t.Errorf("Release error %v, want LeaseLost", err)
			}
			if after := len(u.requests(nil)); after != before {
				t.Error("Release on a settled job sent a request")
			}
			return nil
		}))
	})

	t.Run("oversized results are refused", func(t *testing.T) {
		u := newUnitStub(t, claimRoute)
		big := map[string]any{"blob": strings.Repeat("x", 4096)}
		expectCanceled(t, u.work(u.queue(), func(ctx context.Context, job *Job) error {
			before := len(u.requests(nil))
			var tooLarge *PayloadTooLargeError
			if err := job.Complete(ctx, CompleteOptions{Data: big}); !errors.As(err, &tooLarge) {
				t.Errorf("Complete error %v, want PayloadTooLarge", err)
			}
			if err := job.Progress(ctx, big); !errors.As(err, &tooLarge) {
				t.Errorf("Progress error %v, want PayloadTooLarge", err)
			}
			if after := len(u.requests(nil)); after != before {
				t.Error("an oversized payload was sent")
			}
			if !job.Held() {
				t.Error("a refused write released the job")
			}
			return nil
		}))
	})
}

func TestTwoWorkLoopsShareOneChangesRequest(t *testing.T) {
	var mu sync.Mutex
	inflight, peak := 0, 0
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch {
		case isViewInfo(r):
			return unitViewInfo(), nil
		case isPage("urgent")(r), isPage("default")(r):
			return unitPage(), nil
		case isChanges(r):
			mu.Lock()
			inflight++
			peak = max(peak, inflight)
			mu.Unlock()
			<-r.Ctx.Done()
			mu.Lock()
			inflight--
			mu.Unlock()
			return nil, r.Ctx.Err()
		}
		return nil, errors.New("unrouted")
	})
	ctx, cancel := context.WithCancel(context.Background())
	var wg sync.WaitGroup
	for range 2 {
		q := u.queue()
		wg.Add(1)
		go func() {
			defer wg.Done()
			_ = q.Work(ctx, WorkOptions{Worker: "worker-1"}, func(*Job) error { return nil })
		}()
	}
	deadline := time.Now().Add(2 * time.Second)
	for len(u.requests(isPage("default"))) < 2 && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	time.Sleep(50 * time.Millisecond)
	cancel()
	wg.Wait()
	if n := len(u.requests(isPage("default"))); n != 2 {
		t.Fatalf("%d scans, want one per loop", n)
	}
	if n := len(u.requests(isChanges)); n != 1 || peak != 1 {
		t.Errorf("%d changes requests (peak %d in flight), want one shared request", n, peak)
	}
	if n := len(u.requests(isViewInfo)); n != 1 {
		t.Errorf("%d view-info reads, want one per process", n)
	}
}

var quotaSpent = jsonStatus(http.StatusTooManyRequests, map[string]any{"error": "quota_exceeded"}, nil)

func expectQuota(t *testing.T, err error, status int) {
	t.Helper()
	var quota *QuotaExceededError
	if !errors.As(err, &quota) || quota.Status != status {
		t.Errorf("error %v, want QuotaExceeded %d", err, status)
	}
}

func TestQueueQuotaAnswerStopsTheCaller(t *testing.T) {
	t.Run("429 quota on a claim", func(t *testing.T) {
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			switch {
			case isViewInfo(r):
				return unitViewInfo(), nil
			case isPage("urgent")(r):
				return unitPage(unitRow("urgent", 1, nil), unitRow("urgent", 2, nil)), nil
			case isAppend(stateClaimed)(r):
				return quotaSpent, nil
			}
			return nil, errors.New("unexpected " + r.Method + " " + r.Path)
		})
		expectQuota(t, u.work(u.queue(), nil), http.StatusTooManyRequests)
		if n := len(u.requests(isAppend(""))); n != 1 {
			t.Errorf("%d appends, want 1 (none after the quota answer)", n)
		}
	})

	t.Run("429 quota on a sweep expire", func(t *testing.T) {
		aged := map[string]any{"expires_at": "2026-12-05T09:00:00.000Z"}
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			switch {
			case isPage("urgent")(r):
				return unitPage(unitRow("urgent", 1, aged), unitRow("urgent", 2, aged)), nil
			case isPage("default")(r):
				return unitPage(), nil
			case isAppend(stateExpired)(r):
				return quotaSpent, nil
			}
			return nil, errors.New("unexpected " + r.Method + " " + r.Path)
		})
		_, err := u.queue().Sweep(context.Background())
		expectQuota(t, err, http.StatusTooManyRequests)
		if n := len(u.requests(isAppend(""))); n != 1 {
			t.Errorf("%d appends, want 1 (none after the quota answer)", n)
		}
	})

	t.Run("402 on the ambiguous-outcome read", func(t *testing.T) {
		u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
			switch {
			case isViewInfo(r):
				return unitViewInfo(), nil
			case isPage("urgent")(r):
				return unitPage(unitRow("urgent", 1, nil), unitRow("urgent", 2, nil)), nil
			case isAppend(stateClaimed)(r):
				return jsonStatus(http.StatusServiceUnavailable, nil, nil), nil
			case isEventQuery(r):
				return jsonStatus(http.StatusPaymentRequired, map[string]any{"error": "payment_required"}, nil), nil
			}
			return nil, errors.New("unexpected " + r.Method + " " + r.Path)
		})
		err := u.work(u.queue(), nil)
		expectQuota(t, err, http.StatusPaymentRequired)
		var unknown *OutcomeUnknownError
		if errors.As(err, &unknown) {
			t.Errorf("error %v is OutcomeUnknown", err)
		}
		if n := len(u.requests(isAppend(""))); n != 1 {
			t.Errorf("%d appends, want 1", n)
		}
	})
}

func TestQueueChangesJoinerFromAnotherAfterReportsNothingChanged(t *testing.T) {
	release := make(chan struct{})
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		if !isChanges(r) {
			return nil, errors.New("unexpected " + r.Method + " " + r.Path)
		}
		<-release
		return jsonOK(map[string]any{"view": "queue_triage", "changes": []any{map[string]any{"key": "urgent:500000000:queue:triage:item:" + unitID(1)}}, "revision": 9, "caught_up": true, "generation": 1}), nil
	})
	owner, joiner := u.queue(), u.queue()
	ctx := context.Background()
	type result struct {
		page *ViewChangesPage
		err  error
	}
	await := func(q *Queue, after int64) chan result {
		out := make(chan result, 1)
		go func() {
			page, _, err := q.awaitChanges(ctx, after, 10*time.Second)
			out <- result{page, err}
		}()
		return out
	}
	waiters := func() int {
		s := owner.shared
		s.pollMu.Lock()
		defer s.pollMu.Unlock()
		if s.poll == nil {
			return 0
		}
		return s.poll.waiters
	}
	waitWaiters := func(n int) {
		deadline := time.Now().Add(2 * time.Second)
		for waiters() < n && time.Now().Before(deadline) {
			time.Sleep(time.Millisecond)
		}
	}
	ownerDone := await(owner, 7)
	waitWaiters(1)
	behind := await(joiner, 3)
	same := await(u.queue(), 7)
	waitWaiters(3)
	close(release)

	got := <-ownerDone
	if got.err != nil || got.page.Revision != 9 || len(got.page.Changes) != 1 {
		t.Errorf("owner page %+v, %v; want revision 9 with one change", got.page, got.err)
	}
	got = <-behind
	if got.err != nil || got.page.Revision != 3 || !got.page.CaughtUp || len(got.page.Changes) != 0 {
		t.Errorf("joiner at after 3 got %+v, %v; want nothing changed at revision 3", got.page, got.err)
	}
	got = <-same
	if got.err != nil || got.page.Revision != 9 || len(got.page.Changes) != 1 {
		t.Errorf("joiner at after 7 got %+v, %v; want the owner's page", got.page, got.err)
	}
	if n := len(u.requests(isChanges)); n != 1 {
		t.Errorf("%d changes requests, want one shared request", n)
	}
}

func TestQueueDismissRefusesARowThatFailsBinding(t *testing.T) {
	key := func(lane, id string) string { return lane + ":500000000:queue:triage:item:" + id }
	valid := QueueRow{ID: unitID(1), Key: key("urgent", unitID(1)), Lane: "urgent", Rank: 500000000, Status: "enqueued", Seq: 1}
	cases := map[string]func(*QueueRow){
		"key in another lane":  func(r *QueueRow) { r.Key = key("default", unitID(1)) },
		"key for another item": func(r *QueueRow) { r.Key = key("urgent", unitID(2)) },
		"key of another queue": func(r *QueueRow) { r.Key = "urgent:500000000:queue:billing:item:" + unitID(1) },
		"rank not in the key":  func(r *QueueRow) { r.Rank = 7 },
		"no key":               func(r *QueueRow) { r.Key = "" },
		"seq zero":             func(r *QueueRow) { r.Seq = 0 },
	}
	for name, forge := range cases {
		t.Run(name, func(t *testing.T) {
			u := newUnitStub(t, func(*unitStub, unitReq) (*fixtureResponse, error) { return nil, errors.New("no request expected") })
			row := valid
			forge(&row)
			err := u.queue().Dismiss(context.Background(), row, DismissOptions{})
			var invalid *InvalidQueueInputError
			if !errors.As(err, &invalid) || invalid.Field != "item" {
				t.Errorf("Dismiss error %v, want InvalidQueueInput item", err)
			}
			if n := len(u.requests(nil)); n != 0 {
				t.Errorf("%d requests sent", n)
			}
		})
	}
}

func TestIngestWithOptionsValidatesCaller(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) { return ack(1), nil })
	for _, caller := range []string{"Queue.triage", "1queue", "queue triage", "queue.triage\n", strings.Repeat("a", 65)} {
		_, err := u.client.IngestWithOptions(context.Background(), "t.created", "t-1", map[string]any{}, IngestOptions{Caller: caller})
		if !errors.Is(err, ErrInvalidCaller) {
			t.Errorf("caller %q: error %v, want ErrInvalidCaller", caller, err)
		}
	}
	if n := len(u.requests(nil)); n != 0 {
		t.Fatalf("%d requests sent for invalid callers", n)
	}
	if _, err := u.client.IngestWithOptions(context.Background(), "t.created", "t-1", map[string]any{}, IngestOptions{Caller: "queue.triage_1"}); err != nil {
		t.Fatalf("IngestWithOptions: %v", err)
	}
	if reqs := u.requests(nil); len(reqs) != 1 || reqs[0].Header.Get(callerHeader) != "queue.triage_1" {
		t.Errorf("requests %v, want one carrying the caller header", reqs)
	}
}

func TestQueueInstructionSetIsClosed(t *testing.T) {
	methods := func(v any) []string {
		typ := reflect.TypeOf(v)
		var names []string
		for i := range typ.NumMethod() {
			names = append(names, typ.Method(i).Name)
		}
		slices.Sort(names)
		return names
	}
	if got, want := methods(&Queue{}), []string{"Dismiss", "Enqueue", "EnsureView", "List", "MigrateView", "Sweep", "Work"}; !reflect.DeepEqual(got, want) {
		t.Errorf("Queue methods %v, want %v", got, want)
	}
	if got, want := methods(&Job{}), []string{"Complete", "Data", "Extend", "Fail", "Held", "Progress", "Release", "Version"}; !reflect.DeepEqual(got, want) {
		t.Errorf("Job methods %v, want %v", got, want)
	}
}

func TestULIDsAreMonotonicWithinAMillisecond(t *testing.T) {
	src := &ulidSource{clock: func() time.Time { return unitEpoch }}
	prev := src.next()
	for range 1000 {
		next := src.next()
		if !isULID(next) || next <= prev {
			t.Fatalf("ULID %s does not sort after %s", next, prev)
		}
		prev = next
	}
	if got := encodeULID(uint64(unitEpoch.UnixMilli()), [10]byte{})[:10]; got != src.next()[:10] {
		t.Errorf("time prefix %s does not encode the clock", got)
	}
}

func TestQueueRetryAfterRule(t *testing.T) {
	u := newUnitStub(t, nil)
	q := u.queue()
	cases := map[string]time.Duration{
		"2":                             2 * time.Second,
		"600":                           time.Minute,
		"1.5":                           0,
		"-1":                            0,
		"Sat, 05 Dec 2026 10:00:30 GMT": 30 * time.Second,
		"soon":                          0,
	}
	for value, want := range cases {
		resp := &response{header: http.Header{"Retry-After": []string{value}}}
		if got := q.retryAfter(resp); got != want {
			t.Errorf("Retry-After %q = %s, want %s", value, got, want)
		}
	}
}

func TestPayloadMeasureKeepsLineSeparatorsRaw(t *testing.T) {
	payload := enqueuedPayload{
		Lane: "urgent", Rank: "500000000", Seq: 1, ExpiresAt: "2026-12-19T10:00:00.000Z",
		Data: map[string]any{"t": "a" + lineSeparator + "b" + paragraphSeparator + "c"},
	}
	want := `{"lane":"urgent","rank":"500000000","seq":1,"expires_at":"2026-12-19T10:00:00.000Z","data":{"t":"a` + lineSeparator + `b` + paragraphSeparator + `c"}}`
	got, err := encodeJSON(payload)
	if err != nil {
		t.Fatalf("encodeJSON: %v", err)
	}
	if string(got) != want {
		t.Errorf("payload\n got %s\nwant %s", got, want)
	}

	u := newUnitStub(t, nil)
	body, err := u.queue().encodeAppend("queue.triage.item.enqueued", "queue:triage:item:"+unitID(1), new(int64), payload)
	if err != nil {
		t.Fatalf("encodeAppend: %v", err)
	}
	if !strings.Contains(string(body), want) || strings.Contains(string(body), `\u202`) {
		t.Errorf("envelope does not carry the measured payload bytes: %s", body)
	}
}

func TestLiteralBackslashU2028IsLeftEscaped(t *testing.T) {
	bs := `\`
	escLS, escPS := bs+"u20"+"28", bs+"u20"+"29"
	cases := map[string]string{
		escLS:                            `"` + bs + escLS + `"`,
		bs + bs + escPS:                  `"` + strings.Repeat(bs, 5) + escPS + `"`,
		bs + lineSeparator:               `"` + bs + bs + lineSeparator + `"`,
		"x" + escLS + paragraphSeparator: `"x` + bs + escLS + paragraphSeparator + `"`,
	}
	for in, want := range cases {
		got, err := encodeJSON(in)
		if err != nil {
			t.Fatalf("encodeJSON: %v", err)
		}
		if string(got) != want {
			t.Errorf("encodeJSON(%q) = %s, want %s", in, got, want)
		}
		var back string
		if err := json.Unmarshal(got, &back); err != nil || back != in {
			t.Errorf("encodeJSON(%q) does not decode back: %q, %v", in, back, err)
		}
	}
}

func TestQueueEnsureViewDefinesAMissingViewOnceAndCachesIt(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		switch r.Method {
		case http.MethodGet:
			return jsonStatus(http.StatusNotFound, map[string]any{"error": "view_not_found"}, nil), nil
		case http.MethodPut:
			return jsonOK(map[string]any{"name": "queue_triage", "generation": 1, "definition": r.Body}), nil
		}
		return nil, errors.New("unexpected " + r.Method)
	})
	q := u.queue()
	for range 2 {
		if err := q.EnsureView(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
	reqs := u.requests(nil)
	if len(reqs) != 2 || reqs[0].Method != http.MethodGet || reqs[1].Method != http.MethodPut || reqs[1].Path != "/api/v1/views/queue_triage" {
		t.Fatalf("requests %+v", reqs)
	}
}

func TestQueueEnsureViewWithoutDefineReportsTheMissingView(t *testing.T) {
	u := newUnitStub(t, func(u *unitStub, r unitReq) (*fixtureResponse, error) {
		return jsonStatus(http.StatusNotFound, map[string]any{"error": "view_not_found"}, nil), nil
	})
	var missing *ViewNotDefinedError
	if err := u.queue(func(o *QueueOptions) { o.NoDefineView = true }).EnsureView(context.Background()); !errors.As(err, &missing) {
		t.Fatalf("err %v", err)
	}
}

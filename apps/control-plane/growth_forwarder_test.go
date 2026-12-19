package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// forwarderCore is an in-memory growth tenant: a positioned feed with a
// bumpable epoch, and the growth_forwarder read model with Core's revision
// CAS and its refusal of a regressing checkpoint without reset.
type forwarderCore struct {
	mu        sync.Mutex
	events    []clients.FeedEvent
	epoch     uint64
	revision  uint64
	cursor    *clients.FeedCursor
	commits   []clients.ReadModelCommit
	failPut   error
	rejectPut bool
	// afterPage runs once, outside the lock, after the first forwarded page.
	afterPage func()
}

func newForwarderCore() *forwarderCore { return &forwarderCore{epoch: 1} }

func (c *forwarderCore) add(id, eventType, aid string, extra map[string]any) {
	c.mu.Lock()
	defer c.mu.Unlock()
	payload := map[string]any{"aid": aid, "occurred_at": "2026-12-18T10:00:00Z", "traffic_role": "production", "backfilled": false}
	if eventType == growth.EventSignup {
		payload["method"] = "email"
		payload["plan_tier"] = "trial"
		payload["events_baseline"] = float64(0)
	}
	for k, v := range extra {
		payload[k] = v
	}
	c.events = append(c.events, clients.FeedEvent{ID: id, EventType: eventType, EntityID: growth.EntityID(eventType, aid), Payload: payload})
}

func (c *forwarderCore) EventFeed(_ context.Context, req clients.FeedRequest) (*clients.FeedPage, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	start := uint64(0)
	if req.From != nil {
		if req.From.Epoch != c.epoch || req.From.Position > uint64(len(c.events)) {
			return nil, clients.ErrFeedEpochChanged
		}
		start = req.From.Position
	}
	page := &clients.FeedPage{Head: clients.FeedCursor{Epoch: c.epoch, Position: uint64(len(c.events))}}
	pos := start
	for pos < uint64(len(c.events)) && len(page.Events) < req.Limit {
		e := c.events[pos]
		pos++
		if matchesAnyPrefix(e.EventType, req.Prefixes) {
			page.Events = append(page.Events, e)
			page.Positions = append(page.Positions, pos)
		}
	}
	page.Cursor = clients.FeedCursor{Epoch: c.epoch, Position: pos}
	page.CaughtUp = pos >= uint64(len(c.events))
	if hook := c.afterPage; hook != nil && !onlyErased(req.Prefixes) && len(page.Events) > 0 {
		c.afterPage = nil
		c.mu.Unlock()
		hook()
		c.mu.Lock()
	}
	return page, nil
}

func onlyErased(prefixes []string) bool {
	return len(prefixes) == 1 && prefixes[0] == growth.EventErased
}

func matchesAnyPrefix(eventType string, prefixes []string) bool {
	for _, p := range prefixes {
		if strings.HasPrefix(eventType, p) {
			return true
		}
	}
	return len(prefixes) == 0
}

func (c *forwarderCore) ReadModel(_ context.Context, tenant, name string) (*clients.ReadModelPage, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if tenant != "growth" || name != "growth_forwarder" {
		return nil, errors.New("wrong read model")
	}
	page := &clients.ReadModelPage{Revision: c.revision, Rows: map[string]json.RawMessage{}}
	if c.cursor != nil {
		row, err := json.Marshal(c.cursor)
		if err != nil {
			return nil, err
		}
		page.Rows["cursor"] = row
		cp := *c.cursor
		page.Checkpoint = &cp
	}
	return page, nil
}

func (c *forwarderCore) CommitReadModel(_ context.Context, tenant, name string, commit clients.ReadModelCommit) (uint64, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if tenant != "growth" || name != "growth_forwarder" {
		return 0, errors.New("wrong read model")
	}
	if c.failPut != nil {
		err := c.failPut
		c.failPut = nil
		return 0, err
	}
	if commit.ExpectedRevision != c.revision {
		return 0, clients.ErrReadModelConflict
	}
	regress := c.cursor != nil && (commit.Checkpoint.Epoch != c.cursor.Epoch || commit.Checkpoint.Position < c.cursor.Position)
	if c.rejectPut || (regress && !commit.Reset) {
		c.rejectPut = false
		return 0, clients.ErrReadModelRejected
	}
	c.commits = append(c.commits, commit)
	c.revision++
	cp := commit.Checkpoint
	c.cursor = &cp
	return c.revision, nil
}

func (c *forwarderCore) stored() *clients.FeedCursor {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.cursor == nil {
		return nil
	}
	cp := *c.cursor
	return &cp
}

// fakePostHog records /batch/ bodies and answers with a settable status.
type fakePostHog struct {
	mu      sync.Mutex
	status  int
	batches []map[string]any
	server  *httptest.Server
}

func newFakePostHog(t *testing.T) *fakePostHog {
	t.Helper()
	p := &fakePostHog{status: http.StatusOK}
	p.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(r.Body)
		if err != nil || r.URL.Path != "/batch/" || r.Method != http.MethodPost {
			t.Errorf("unexpected PostHog request %s %s", r.Method, r.URL)
		}
		var decoded map[string]any
		if err := json.Unmarshal(body, &decoded); err != nil {
			t.Errorf("batch body: %v", err)
		}
		p.mu.Lock()
		defer p.mu.Unlock()
		p.batches = append(p.batches, decoded)
		w.WriteHeader(p.status)
	}))
	t.Cleanup(p.server.Close)
	return p
}

func (p *fakePostHog) setStatus(s int) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.status = s
}

// sent lists every posted batch item, in order.
func (p *fakePostHog) sent(t *testing.T) []map[string]any {
	t.Helper()
	p.mu.Lock()
	defer p.mu.Unlock()
	var items []map[string]any
	for _, b := range p.batches {
		if b["api_key"] != "phc_test" {
			t.Errorf("api_key = %v", b["api_key"])
		}
		list, ok := b["batch"].([]any)
		if !ok {
			t.Fatalf("batch missing: %v", b)
		}
		for _, item := range list {
			items = append(items, asMap(t, item))
		}
	}
	return items
}

func (p *fakePostHog) posts() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return len(p.batches)
}

const (
	aidA = "t_aaaaaaaaaaaaaaaaaaaaaaaaaa"
	aidB = "t_bbbbbbbbbbbbbbbbbbbbbbbbbb"
)

func newTestForwarder(core *forwarderCore, ph *fakePostHog) *growthForwarder {
	return newGrowthForwarder(core, usecases.GrowthConfig{
		Secret: []byte("s"), Token: "phc_test", Tenant: "growth", Production: true, PostHogBatch: ph.server.URL + "/batch/",
	})
}

func TestForwarderPostsAndAdvancesOn200(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, map[string]any{
		"attribution": map[string]any{"campaign_source": "github", "discovery_source": "claude"},
	})
	core.add("22222222-2222-2222-2222-222222222222", growth.EventFirstEvent, aidA, nil)
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())

	items := ph.sent(t)
	if len(items) != 2 {
		t.Fatalf("sent %d items, want 2", len(items))
	}
	signup := items[0]
	if signup["event"] != "signup" || signup["distinct_id"] != aidA || signup["uuid"] != "11111111-1111-1111-1111-111111111111" ||
		signup["timestamp"] != "2026-12-18T10:00:00Z" {
		t.Fatalf("signup item: %v", signup)
	}
	props := asMap(t, signup["properties"])
	if props["bet"] != "allsource" || props["source"] != "server" || props["tracking_schema"] != float64(1) ||
		props["analytics_test"] != false || props["traffic_role"] != "production" || props["campaign_source"] != "github" ||
		props["method"] != "email" {
		t.Fatalf("signup properties: %v", props)
	}
	setOnce := asMap(t, props["$set_once"])
	if setOnce["campaign_source"] != "github" || setOnce["discovery_source"] != "claude" || len(setOnce) != 2 {
		t.Fatalf("$set_once: %v", setOnce)
	}
	if items[1]["event"] != "first_event" {
		t.Fatalf("milestone item: %v", items[1])
	}
	if _, ok := asMap(t, items[1]["properties"])["$set_once"]; ok {
		t.Fatal("$set_once on a milestone")
	}
	if got := core.stored(); got == nil || *got != (clients.FeedCursor{Epoch: 1, Position: 2}) {
		t.Fatalf("cursor = %+v, want {1 2}", got)
	}
}

func TestForwarderHoldsCursorOnPostHogFailure(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	ph.setStatus(http.StatusInternalServerError)
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	if core.stored() != nil || len(core.commits) != 0 {
		t.Fatalf("cursor moved on PostHog 500: %+v", core.stored())
	}
	ph.setStatus(http.StatusOK)
	fw.tick(t.Context())
	if got := core.stored(); got == nil || got.Position != 1 {
		t.Fatalf("cursor after recovery = %+v", got)
	}
}

func TestForwarderPostsOnlyAllowlistedProperties(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, map[string]any{"tenant_id": "onboard-alice", "email": "a@b.c"})
	newTestForwarder(core, ph).tick(t.Context())
	items := ph.sent(t)
	if len(items) != 1 {
		t.Fatalf("sent %d items", len(items))
	}
	allowed := map[string]bool{
		"bet": true, "tracking_schema": true, "traffic_role": true, "analytics_test": true, "source": true,
		"method": true, "plan_tier": true, "backfilled": true, "campaign_source": true, "campaign_medium": true,
		"campaign_name": true, "campaign_content": true, "ai_referral": true, "discovery_source": true, "$set_once": true,
	}
	for k, v := range asMap(t, items[0]["properties"]) {
		if !allowed[k] {
			t.Errorf("property %q posted", k)
		}
		if s, ok := v.(string); ok && (s == "onboard-alice" || strings.Contains(s, "@")) {
			t.Errorf("identifier leaked in %q", k)
		}
	}
	for k := range items[0] {
		if k != "event" && k != "distinct_id" && k != "uuid" && k != "timestamp" && k != "properties" {
			t.Errorf("batch item key %q posted", k)
		}
	}
}

func TestForwarderSkipsShapeFailuresAndAdvances(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, "t_BAD", nil)
	core.add("22222222-2222-2222-2222-222222222222", growth.EventSignup, aidA, map[string]any{"method": "sso"})
	core.add("33333333-3333-3333-3333-333333333333", growth.EventSignup, aidB, nil)
	newTestForwarder(core, ph).tick(t.Context())
	items := ph.sent(t)
	if len(items) != 1 || items[0]["distinct_id"] != aidB {
		t.Fatalf("sent %v, want only %s", items, aidB)
	}
	if got := core.stored(); got == nil || got.Position != 3 {
		t.Fatalf("cursor = %+v, want position 3", got)
	}
}

func TestForwarderAdvancesOnAllSkippedPage(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, "t_BAD", nil)
	core.add("22222222-2222-2222-2222-222222222222", growth.EventErased, aidA, nil)
	newTestForwarder(core, ph).tick(t.Context())
	if ph.posts() != 0 {
		t.Fatalf("posted %d batches for an all-skipped page", ph.posts())
	}
	if got := core.stored(); got == nil || got.Position != 2 {
		t.Fatalf("cursor = %+v, want position 2", got)
	}
}

func TestForwarderEmptyFeedWritesNothing(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	fw.tick(t.Context())
	if ph.posts() != 0 || len(core.commits) != 0 {
		t.Fatalf("empty feed: %d posts, %d commits", ph.posts(), len(core.commits))
	}
}

func TestForwarderNeverSendsErasedAID(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	core.add("22222222-2222-2222-2222-222222222222", growth.EventSignup, aidB, nil)
	core.add("33333333-3333-3333-3333-333333333333", growth.EventErased, aidA, nil)
	core.add("44444444-4444-4444-4444-444444444444", growth.EventFirstEvent, aidA, nil)

	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())

	// Cursor reset to the start: a replay must not restore the erased aid.
	core.mu.Lock()
	core.cursor = nil
	core.revision = 0
	core.mu.Unlock()
	fw.tick(t.Context())

	// A new feed generation and a fresh forwarder process.
	core.mu.Lock()
	core.epoch++
	core.mu.Unlock()
	fresh := newTestForwarder(core, ph)
	fresh.tick(t.Context())

	for _, item := range ph.sent(t) {
		if item["distinct_id"] == aidA {
			t.Fatalf("erased aid sent: %v", item)
		}
	}
	if len(ph.sent(t)) < 2 {
		t.Fatalf("aid B not forwarded across replays: %d items", len(ph.sent(t)))
	}
}

func TestForwarderHonoursErasureRecordedWhileBehind(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("00000000-0000-0000-0000-000000000000", growth.EventSignup, aidA, nil)
	for i := 1; i <= growthForwarderPage; i++ {
		core.add(fmt.Sprintf("00000000-0000-0000-0000-%012d", i), growth.EventFirstEvent, aidB, nil)
	}
	fw := newTestForwarder(core, ph)
	// The forwarder has loaded its erased set and is held back by PostHog.
	ph.setStatus(http.StatusInternalServerError)
	fw.tick(t.Context())
	// The owner erases aid A; its event lies beyond the backlog's first page.
	core.add("99999999-9999-9999-9999-999999999999", growth.EventErased, aidA, nil)
	before := len(ph.sent(t)) // the refused post was made before the erasure
	ph.setStatus(http.StatusOK)
	fw.tick(t.Context())
	after := ph.sent(t)[before:]
	if len(after) == 0 {
		t.Fatal("backlog not forwarded once PostHog recovered")
	}
	for _, item := range after {
		if item["distinct_id"] == aidA {
			t.Fatalf("backlog sent an aid erased after the forwarder started: %v", item)
		}
	}
}

func TestForwarderHonoursErasureRecordedMidTick(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	for i := 0; i < growthForwarderPage; i++ {
		core.add(fmt.Sprintf("10000000-0000-0000-0000-%012d", i), growth.EventFirstEvent, aidB, nil)
	}
	core.add("20000000-0000-0000-0000-000000000000", growth.EventSignup, aidA, nil)
	for i := 1; i < growthForwarderPage; i++ {
		core.add(fmt.Sprintf("30000000-0000-0000-0000-%012d", i), growth.EventFirstQuery, aidB, nil)
	}
	// The owner erases aid A while the forwarder is between its pages.
	core.afterPage = func() {
		core.add("99999999-9999-9999-9999-999999999999", growth.EventErased, aidA, nil)
	}
	newTestForwarder(core, ph).tick(t.Context())
	for _, item := range ph.sent(t) {
		if item["distinct_id"] == aidA {
			t.Fatalf("an erasure recorded mid-tick did not stop a later page: %v", item)
		}
	}
	if len(ph.sent(t)) == 0 {
		t.Fatal("nothing forwarded")
	}
}

func TestForwarderEpochChangeRestartsWithReset(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	core.mu.Lock()
	core.epoch++
	core.mu.Unlock()
	fw.tick(t.Context())
	last := core.commits[len(core.commits)-1]
	if !last.Reset || last.Checkpoint != (clients.FeedCursor{Epoch: 2, Position: 1}) {
		t.Fatalf("commit after epoch bump: %+v", last)
	}
	if !core.commits[0].Ready || core.commits[0].Reset {
		t.Fatalf("first commit: %+v", core.commits[0])
	}
}

func TestForwarderRetriesRejectedCommitWithReset(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	core.rejectPut = true
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	if core.stored() != nil {
		t.Fatal("rejected commit moved the cursor")
	}
	fw.tick(t.Context())
	if len(core.commits) != 1 || !core.commits[0].Reset {
		t.Fatalf("retry after 400: %+v", core.commits)
	}
}

func TestForwarderCrashBeforeCommitResendsSameUUIDs(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	core.add("22222222-2222-2222-2222-222222222222", growth.EventPaid, aidA, nil)
	core.failPut = errors.New("connection reset")
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	fw.tick(t.Context())
	items := ph.sent(t)
	if len(items) != 4 {
		t.Fatalf("sent %d items, want 4 (one resend)", len(items))
	}
	for i := 0; i < 2; i++ {
		if items[i]["uuid"] != items[i+2]["uuid"] {
			t.Fatalf("resend uuid %v != %v", items[i+2]["uuid"], items[i]["uuid"])
		}
	}
	if got := core.stored(); got == nil || got.Position != 2 {
		t.Fatalf("cursor = %+v", got)
	}
}

func TestForwarderStaleRevisionIsNotForced(t *testing.T) {
	core, ph := newForwarderCore(), newFakePostHog(t)
	core.add("11111111-1111-1111-1111-111111111111", growth.EventSignup, aidA, nil)
	core.failPut = clients.ErrReadModelConflict
	fw := newTestForwarder(core, ph)
	fw.tick(t.Context())
	if core.stored() != nil || len(core.commits) != 0 {
		t.Fatal("conflicting commit applied")
	}
}

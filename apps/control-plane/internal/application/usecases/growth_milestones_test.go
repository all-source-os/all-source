package usecases

import (
	"context"
	"fmt"
	"sync"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	"github.com/allsource/control-plane/internal/infrastructure/persistence"
)

// growthLog is an in-memory growth tenant: appends with expected_version 0
// semantics and a positioned feed whose epoch the test can bump.
type growthLog struct {
	mu       sync.Mutex
	events   []clients.FeedEvent
	entities map[string]bool
	epoch    uint64
	ingests  int
}

func newGrowthLog() *growthLog { return &growthLog{entities: map[string]bool{}, epoch: 1} }

func (g *growthLog) IngestEvent(_ context.Context, req clients.IngestEventRequest) (*clients.IngestEventResponse, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	g.ingests++
	if g.entities[req.EntityID] {
		return nil, clients.ErrVersionConflict
	}
	g.entities[req.EntityID] = true
	id := fmt.Sprintf("e-%d", len(g.events)+1)
	g.events = append(g.events, clients.FeedEvent{ID: id, EventType: req.EventType, EntityID: req.EntityID, Payload: req.Payload})
	return &clients.IngestEventResponse{EventID: id}, nil
}

func (g *growthLog) EventFeed(_ context.Context, req clients.FeedRequest) (*clients.FeedPage, error) {
	g.mu.Lock()
	defer g.mu.Unlock()
	start := uint64(0)
	if req.From != nil {
		if req.From.Epoch != g.epoch {
			return nil, clients.ErrFeedEpochChanged
		}
		start = req.From.Position
	}
	page := &clients.FeedPage{Head: clients.FeedCursor{Epoch: g.epoch, Position: uint64(len(g.events))}}
	pos := start
	for pos < uint64(len(g.events)) && len(page.Events) < req.Limit {
		e := g.events[pos]
		pos++
		if matchesPrefix(e.EventType, req.Prefixes) {
			page.Events = append(page.Events, e)
			page.Positions = append(page.Positions, pos)
		}
	}
	page.Cursor = clients.FeedCursor{Epoch: g.epoch, Position: pos}
	page.CaughtUp = pos >= uint64(len(g.events))
	return page, nil
}

func (g *growthLog) ReadModel(context.Context, string, string) (*clients.ReadModelPage, error) {
	return &clients.ReadModelPage{}, nil
}

func (g *growthLog) CommitReadModel(context.Context, string, string, clients.ReadModelCommit) (uint64, error) {
	return 0, nil
}

func matchesPrefix(eventType string, prefixes []string) bool {
	if len(prefixes) == 0 {
		return true
	}
	for _, p := range prefixes {
		if len(eventType) >= len(p) && eventType[:len(p)] == p {
			return true
		}
	}
	return false
}

func (g *growthLog) Count(eventType string) int {
	g.mu.Lock()
	defer g.mu.Unlock()
	n := 0
	for _, e := range g.events {
		if e.EventType == eventType {
			n++
		}
	}
	return n
}

func (g *growthLog) Ingests() int {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.ingests
}

type sweepFixture struct {
	log    *growthLog
	repo   *persistence.MemoryTenantRepository
	outbox *GrowthOutbox
	uc     *TrackGrowthMilestonesUseCase
}

func newSweepFixture(t *testing.T) *sweepFixture {
	t.Helper()
	log := newGrowthLog()
	repo := persistence.NewMemoryTenantRepository()
	outbox := NewGrowthOutbox(log, testGrowthConfig())
	outbox.now = func() time.Time { return time.Date(2026, 12, 18, 10, 0, 0, 0, time.UTC) }
	return &sweepFixture{log: log, repo: repo, outbox: outbox, uc: NewTrackGrowthMilestonesUseCase(log, repo, outbox)}
}

func (f *sweepFixture) tenant(t *testing.T, id string, metadata map[string]any, signedUp bool, baseline int) {
	t.Helper()
	seedTrialTenant(t, f.repo, id, metadata)
	if signedUp {
		if got := f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: id, Method: growth.MethodEmail, EventsBaseline: baseline}); got != GrowthWritten {
			t.Fatalf("seed signup %s: %v", id, got)
		}
	}
}

func quotas(eventsUsed, queriesUsed int) map[string]any {
	return map[string]any{"quotas": map[string]any{"events_used": eventsUsed, "queries_used": queriesUsed}}
}

func TestSweepMilestonesPerMetadata(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "at-baseline", quotas(7, 0), true, 7)
	f.tenant(t, "past-baseline", quotas(8, 0), true, 7)
	f.tenant(t, "queried", quotas(0, 1), true, 0)
	f.tenant(t, "paying", map[string]any{"subscriptions": map[string]any{
		"sub_1": map[string]any{"tier": string(entities.TierStudio), "status": "active"},
	}}, true, 0)
	f.tenant(t, "typed-quotas", map[string]any{"quotas": &entities.QuotaMetadata{EventsUsed: 3}}, true, 0)
	// onboard writes the static "quota" block; only the synced "quotas" mirror counts.
	f.tenant(t, "quota-key-only", map[string]any{"quota": map[string]any{"events_used": 99, "queries_used": 99}}, true, 0)

	f.uc.Execute(context.Background())

	want := map[string][]string{
		"past-baseline": {growth.EventFirstEvent},
		"queried":       {growth.EventFirstQuery},
		"paying":        {growth.EventPaid},
		"typed-quotas":  {growth.EventFirstEvent},
	}
	total := 0
	for tenant, events := range want {
		for _, et := range events {
			if !f.log.entities[growth.EntityID(et, f.outbox.AID(tenant))] {
				t.Errorf("%s: %s not written", tenant, et)
			}
			total++
		}
	}
	milestones := f.log.Count(growth.EventFirstEvent) + f.log.Count(growth.EventFirstQuery) + f.log.Count(growth.EventPaid)
	if milestones != total {
		t.Fatalf("milestones written = %d, want %d", milestones, total)
	}
}

func TestSweepIgnoresUntrackedTenants(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "no-signup", quotas(50, 5), false, 0)
	f.uc.Execute(context.Background())
	if n := f.log.Ingests(); n != 0 {
		t.Fatalf("untracked tenant caused %d writes", n)
	}
}

func TestSweepSteadyStateWritesNothing(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "active", quotas(10, 3), true, 0)
	f.uc.Execute(context.Background())
	after := f.log.Ingests()
	f.uc.Execute(context.Background())
	f.uc.Execute(context.Background())
	if n := f.log.Ingests(); n != after {
		t.Fatalf("indexed milestones re-sent: %d writes after steady state", n-after)
	}
}

func TestSweepIndexBuiltFromFeedSkipsWrittenMilestones(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "active", quotas(10, 3), true, 0)
	f.uc.Execute(context.Background())
	before := f.log.Ingests()
	// A restarted control plane builds its index from the feed alone.
	fresh := NewTrackGrowthMilestonesUseCase(f.log, f.repo, f.outbox)
	fresh.Execute(context.Background())
	if n := f.log.Ingests(); n != before {
		t.Fatalf("restart re-sent %d milestones", n-before)
	}
}

func TestSweepRebuildsIndexOnEpochChange(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "old", quotas(10, 0), true, 0)
	f.uc.Execute(context.Background())
	f.log.epoch++
	f.tenant(t, "new", quotas(1, 0), true, 0)
	before := f.log.Ingests()
	f.uc.Execute(context.Background())
	if n := f.log.Ingests() - before; n != 1 {
		t.Fatalf("writes after epoch change = %d, want 1 (new tenant only)", n)
	}
	if !f.log.entities[growth.EntityID(growth.EventFirstEvent, f.outbox.AID("new"))] {
		t.Fatal("new tenant's milestone missing after rebuild")
	}
}

func TestSweepDropsErasedAIDs(t *testing.T) {
	f := newSweepFixture(t)
	f.tenant(t, "gone", quotas(10, 3), true, 0)
	f.outbox.Append(context.Background(), "gone", growth.EventErased, map[string]any{
		"aid": f.outbox.AID("gone"), "occurred_at": "2026-12-18T10:00:00Z",
	})
	before := f.log.Ingests()
	f.uc.Execute(context.Background())
	if n := f.log.Ingests(); n != before {
		t.Fatalf("erased aid got %d writes", n-before)
	}
}

func TestSweepMilestoneCarriesSignupRole(t *testing.T) {
	f := newSweepFixture(t)
	seedTrialTenant(t, f.repo, "old-tenant", quotas(5, 0))
	f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: "old-tenant", Method: growth.MethodEmail, AnalyticsTest: true, Backfilled: true})
	f.uc.Execute(context.Background())
	for _, e := range f.log.events {
		if e.EventType == growth.EventFirstEvent {
			if e.Payload["traffic_role"] != growth.TrafficTest || e.Payload["backfilled"] != true {
				t.Fatalf("milestone payload: %v", e.Payload)
			}
			return
		}
	}
	t.Fatal("no first_event written")
}

func TestTrialExpiredWrittenOnlyBySweepSuspension(t *testing.T) {
	f := newSweepFixture(t)
	now := time.Date(2026, 6, 20, 0, 0, 0, 0, time.UTC)
	expired := trialMeta(now.Add(-24 * time.Hour))

	seedTrialTenant(t, f.repo, "expired-trial", expired)
	if got := f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: "expired-trial", Method: growth.MethodEmail, AnalyticsTest: true, Backfilled: true}); got != GrowthWritten {
		t.Fatalf("seed signup: %v", got)
	}
	// Untracked: no growth.signup, so it is not in the funnel at all.
	seedTrialTenant(t, f.repo, "untracked-trial", expired)
	// Erased after signup.
	seedTrialTenant(t, f.repo, "erased-trial", expired)
	f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: "erased-trial", Method: growth.MethodEmail})
	f.outbox.Append(context.Background(), "erased-trial", growth.EventErased, map[string]any{
		"aid": f.outbox.AID("erased-trial"), "occurred_at": "2026-06-19T00:00:00Z",
	})
	// Suspended by an admin, not by the trial sweep.
	adminSuspended := seedTrialTenant(t, f.repo, "admin-suspended", expired)
	f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: "admin-suspended", Method: growth.MethodEmail})
	adminSuspended.Suspend()
	if err := f.repo.Update(adminSuspended); err != nil {
		t.Fatal(err)
	}

	uc := NewExpireTrialsUseCase(f.repo, persistence.NewMemoryAuditRepository(), nil).WithClock(fixedClock(now)).WithGrowth(f.uc)
	uc.ExecuteAll(context.Background())
	uc.ExecuteAll(context.Background())

	if n := f.log.Count(growth.EventTrialExpired); n != 1 {
		t.Fatalf("trial_expired events = %d, want 1 (tracked, not erased, swept)", n)
	}
	for _, e := range f.log.events {
		if e.EventType != growth.EventTrialExpired {
			continue
		}
		if e.EntityID != growth.EntityID(growth.EventTrialExpired, f.outbox.AID("expired-trial")) {
			t.Fatalf("trial_expired for %s", e.EntityID)
		}
		if e.Payload["traffic_role"] != growth.TrafficTest || e.Payload["backfilled"] != true {
			t.Fatalf("trial_expired must carry the signup's role and backfill flag: %v", e.Payload)
		}
	}
}

// flakyFeed fails its first n EventFeed calls.
type flakyFeed struct {
	*growthLog
	failures int
}

func (f *flakyFeed) EventFeed(ctx context.Context, req clients.FeedRequest) (*clients.FeedPage, error) {
	if f.failures > 0 {
		f.failures--
		return nil, fmt.Errorf("core unavailable")
	}
	return f.growthLog.EventFeed(ctx, req)
}

func TestTrialExpiredRetriedAfterFeedFailure(t *testing.T) {
	f := newSweepFixture(t)
	seedTrialTenant(t, f.repo, "expired-trial", quotas(0, 0))
	f.outbox.RecordSignup(context.Background(), GrowthSignup{TenantID: "expired-trial", Method: growth.MethodEmail})
	feed := &flakyFeed{growthLog: f.log, failures: 1}
	uc := NewTrackGrowthMilestonesUseCase(feed, f.repo, f.outbox)

	uc.RecordTrialExpired(context.Background(), "expired-trial", time.Date(2026, 6, 20, 0, 0, 0, 0, time.UTC))
	if n := f.log.Count(growth.EventTrialExpired); n != 0 {
		t.Fatalf("written despite the feed failure: %d", n)
	}
	// The tenant is suspended now, so the trial sweep never offers it again;
	// the next milestone sweep must finish the job.
	uc.Execute(context.Background())
	if n := f.log.Count(growth.EventTrialExpired); n != 1 {
		t.Fatalf("trial_expired after retry = %d, want 1", n)
	}
	for _, e := range f.log.events {
		if e.EventType == growth.EventTrialExpired && e.Payload["occurred_at"] != "2026-06-20T00:00:00Z" {
			t.Fatalf("retry lost the suspension time: %v", e.Payload)
		}
	}
}

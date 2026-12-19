package usecases

import (
	"context"
	"errors"
	"log"
	"sync"
	"time"

	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/domain/repositories"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// growthFeedPrefixes are the growth event families the sweep and the
// forwarder read.
var growthFeedPrefixes = []string{growth.EventSignup, "growth.milestone.", growth.EventErased}

const growthFeedPage = 100

type growthFeedReader interface {
	EventFeed(ctx context.Context, req clients.FeedRequest) (*clients.FeedPage, error)
}

type trackedSignup struct {
	baseline    int64
	trafficRole string
	backfilled  bool
}

// growthIndex is the sweep's view of the growth tenant: tracked tenants by
// aid, the milestones already written, and erased aids.
type growthIndex struct {
	cursor  *clients.FeedCursor
	tracked map[string]trackedSignup
	done    map[string]map[string]bool
	erased  map[string]bool
}

func newGrowthIndex() *growthIndex {
	return &growthIndex{tracked: map[string]trackedSignup{}, done: map[string]map[string]bool{}, erased: map[string]bool{}}
}

func (ix *growthIndex) markDone(aid, eventType string) {
	if ix.done[aid] == nil {
		ix.done[aid] = map[string]bool{}
	}
	ix.done[aid][eventType] = true
}

func (ix *growthIndex) apply(e clients.FeedEvent) {
	aid, ok := e.Payload["aid"].(string)
	if !ok || !growth.ValidAID(aid) {
		return
	}
	switch {
	case e.EventType == growth.EventSignup:
		role, _ := e.Payload["traffic_role"].(string)   //nolint:errcheck // absent role reads as production below
		backfilled, _ := e.Payload["backfilled"].(bool) //nolint:errcheck // absent flag means not backfilled
		if role != growth.TrafficTest {
			role = growth.TrafficProduction
		}
		ix.tracked[aid] = trackedSignup{baseline: toInt64Val(e.Payload["events_baseline"]), trafficRole: role, backfilled: backfilled}
	case e.EventType == growth.EventErased:
		ix.erased[aid] = true
		delete(ix.tracked, aid)
	case growth.Kind(e.EventType) != "":
		ix.markDone(aid, e.EventType)
	}
}

// TrackGrowthMilestonesUseCase appends first_event, first_query and paid for
// tracked tenants (ADR-027 §3). It reads tenant metadata only and adds
// nothing to the ingest or query path; a milestone in its index is never
// re-sent, so the steady state makes no Core writes.
type TrackGrowthMilestonesUseCase struct {
	feed    growthFeedReader
	tenants repositories.TenantRepository
	outbox  *GrowthOutbox

	mu    sync.Mutex
	index *growthIndex
	// pendingTrialExpiry holds suspensions whose trial_expired could not be
	// recorded yet. The trial sweep never offers a suspended tenant again, so
	// the milestone sweep retries them.
	pendingTrialExpiry map[string]time.Time
}

// NewTrackGrowthMilestonesUseCase wires the sweep.
func NewTrackGrowthMilestonesUseCase(feed growthFeedReader, tenants repositories.TenantRepository, outbox *GrowthOutbox) *TrackGrowthMilestonesUseCase {
	return &TrackGrowthMilestonesUseCase{feed: feed, tenants: tenants, outbox: outbox}
}

// Execute runs one sweep.
func (uc *TrackGrowthMilestonesUseCase) Execute(ctx context.Context) {
	if uc == nil || !uc.outbox.Enabled() {
		return
	}
	uc.mu.Lock()
	defer uc.mu.Unlock()
	if err := uc.catchUp(ctx); err != nil {
		log.Printf("[growth] milestone sweep: feed read failed: %v", err)
		return
	}
	for tenantID, at := range uc.pendingTrialExpiry {
		uc.recordTrialExpired(ctx, tenantID, at)
	}
	tenants, err := uc.tenants.FindAll()
	if err != nil {
		log.Printf("[growth] milestone sweep: tenant list failed: %v", err)
		return
	}
	for _, t := range tenants {
		uc.evaluate(ctx, t)
	}
}

// catchUp folds the growth feed into the index. A new feed epoch discards
// the index and folds the whole feed again.
func (uc *TrackGrowthMilestonesUseCase) catchUp(ctx context.Context) error {
	if uc.index == nil {
		uc.index = newGrowthIndex()
	}
	for rebuilt := false; ; {
		page, err := uc.feed.EventFeed(ctx, clients.FeedRequest{
			TenantID: uc.outbox.cfg.Tenant, Prefixes: growthFeedPrefixes, From: uc.index.cursor, Limit: growthFeedPage,
		})
		if errors.Is(err, clients.ErrFeedEpochChanged) && !rebuilt {
			uc.index = newGrowthIndex()
			rebuilt = true
			continue
		}
		if err != nil {
			return err
		}
		for _, e := range page.Events {
			uc.index.apply(e)
		}
		next := page.Cursor
		uc.index.cursor = &next
		if page.CaughtUp {
			return nil
		}
	}
}

func (uc *TrackGrowthMilestonesUseCase) evaluate(ctx context.Context, t *entities.Tenant) {
	aid := uc.outbox.AID(t.ID)
	signup, ok := uc.index.tracked[aid]
	if !ok || uc.index.erased[aid] {
		return
	}
	eventsUsed, queriesUsed := growthQuotaUsage(t.Metadata)
	checks := []struct {
		eventType string
		reached   bool
	}{
		{growth.EventFirstEvent, eventsUsed > signup.baseline},
		{growth.EventFirstQuery, queriesUsed > 0},
		{growth.EventPaid, tenantHasActivePaidSubscription(t.Metadata)},
	}
	for _, c := range checks {
		if !c.reached || uc.index.done[aid][c.eventType] {
			continue
		}
		result := uc.outbox.Append(ctx, t.ID, c.eventType, map[string]any{
			"aid":          aid,
			"occurred_at":  uc.outbox.now().UTC().Format(time.RFC3339),
			"traffic_role": signup.trafficRole,
			"backfilled":   signup.backfilled,
		})
		if result == GrowthWritten || result == GrowthAlreadyWritten {
			uc.index.markDone(aid, c.eventType)
		}
	}
}

// RecordTrialExpired appends growth.milestone.trial_expired when the trial
// sweep suspends a tenant. Like every milestone it is written only for a
// tracked, non-erased tenant, at most once, carrying the signup's
// traffic_role and backfilled flag.
func (uc *TrackGrowthMilestonesUseCase) RecordTrialExpired(ctx context.Context, tenantID string, at time.Time) {
	if uc == nil || !uc.outbox.Enabled() {
		return
	}
	uc.mu.Lock()
	defer uc.mu.Unlock()
	if err := uc.catchUp(ctx); err != nil {
		log.Printf("[growth] trial_expired: feed read failed, retried on the next sweep: %v", err)
		if uc.pendingTrialExpiry == nil {
			uc.pendingTrialExpiry = map[string]time.Time{}
		}
		uc.pendingTrialExpiry[tenantID] = at
		return
	}
	uc.recordTrialExpired(ctx, tenantID, at)
}

// recordTrialExpired runs with uc.mu held and the index caught up.
func (uc *TrackGrowthMilestonesUseCase) recordTrialExpired(ctx context.Context, tenantID string, at time.Time) {
	aid := uc.outbox.AID(tenantID)
	signup, ok := uc.index.tracked[aid]
	if !ok || uc.index.erased[aid] || uc.index.done[aid][growth.EventTrialExpired] {
		delete(uc.pendingTrialExpiry, tenantID)
		return
	}
	result := uc.outbox.Append(ctx, tenantID, growth.EventTrialExpired, map[string]any{
		"aid":          aid,
		"occurred_at":  at.UTC().Format(time.RFC3339),
		"traffic_role": signup.trafficRole,
		"backfilled":   signup.backfilled,
	})
	if result == GrowthWritten || result == GrowthAlreadyWritten {
		uc.index.markDone(aid, growth.EventTrialExpired)
		delete(uc.pendingTrialExpiry, tenantID)
		return
	}
	if uc.pendingTrialExpiry == nil {
		uc.pendingTrialExpiry = map[string]time.Time{}
	}
	uc.pendingTrialExpiry[tenantID] = at
}

// growthQuotaUsage reads the "quotas" mirror the usage syncs maintain. The
// "quota" block onboard writes is a static allowance and never counts.
func growthQuotaUsage(metadata map[string]any) (eventsUsed, queriesUsed int64) {
	switch v := metadata["quotas"].(type) {
	case *entities.QuotaMetadata:
		return v.EventsUsed, v.QueriesUsed
	case entities.QuotaMetadata:
		return v.EventsUsed, v.QueriesUsed
	case map[string]any:
		return toInt64Val(v["events_used"]), toInt64Val(v["queries_used"])
	}
	return 0, 0
}

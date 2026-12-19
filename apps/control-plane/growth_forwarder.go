package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"strings"
	"time"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// ADR-027 §4: relays the growth tenant's events to PostHog's batch API under
// the analytics id, keeping its position in the growth_forwarder read model.
// The cursor lives outside the stream it reads, and PostHog deduplicates a
// resend by uuid, so a crash between the POST and the commit loses nothing.

const (
	growthForwarderModel    = "growth_forwarder"
	growthForwarderInterval = 60 * time.Second
	growthForwarderPage     = 100
	// growthForwarderMaxPages bounds one tick; the next tick continues.
	growthForwarderMaxPages = 50
	growthTrackingSchema    = 1
)

var (
	growthForwardPrefixes = []string{growth.EventSignup, "growth.milestone.", growth.EventErased}
	growthErasedPrefixes  = []string{growth.EventErased}
	// growthPayloadKeys are the only payload keys a forwarded event is
	// rebuilt from; everything else in a Core payload is ignored.
	growthPayloadKeys = []string{"aid", "occurred_at", "method", "plan_tier", "events_baseline", "attribution", "traffic_role", "backfilled"}
)

type growthForwarder struct {
	core clients.CoreFeed
	cfg  usecases.GrowthConfig
	http *http.Client

	// erased holds every erased aid of erasedEpoch; nothing is forwarded until
	// it has been read in full for the epoch being forwarded.
	erased       map[string]bool
	erasedEpoch  uint64
	erasedLoaded bool
	// resetNext makes the next commit carry reset: true after Core refused a
	// commit as a regressing checkpoint.
	resetNext bool
	// reported is set after the first tick has logged what it read, so a
	// forwarder that silently reads nothing is visible once per process.
	reported bool
}

func newGrowthForwarder(core clients.CoreFeed, cfg usecases.GrowthConfig) *growthForwarder {
	return &growthForwarder{core: core, cfg: cfg, http: &http.Client{Timeout: 10 * time.Second}}
}

func (f *growthForwarder) run(ctx context.Context, interval time.Duration) {
	t := time.NewTicker(interval)
	defer t.Stop()
	for {
		f.tick(ctx)
		select {
		case <-ctx.Done():
			return
		case <-t.C:
		}
	}
}

// loadErased reads the whole growth.erased feed of the current epoch.
func (f *growthForwarder) loadErased(ctx context.Context) error {
	erased := map[string]bool{}
	var from *clients.FeedCursor
	var epoch uint64
	for {
		page, err := f.core.EventFeed(ctx, clients.FeedRequest{TenantID: f.cfg.Tenant, Prefixes: growthErasedPrefixes, From: from, Limit: growthForwarderPage})
		if errors.Is(err, clients.ErrFeedEpochChanged) {
			erased, from = map[string]bool{}, nil
			continue
		}
		if err != nil {
			return err
		}
		for _, e := range page.Events {
			if aid, ok := e.Payload["aid"].(string); ok {
				erased[aid] = true
			}
		}
		epoch = page.Cursor.Epoch
		next := page.Cursor
		from = &next
		if page.CaughtUp {
			break
		}
	}
	f.erased, f.erasedEpoch, f.erasedLoaded = erased, epoch, true
	return nil
}

// storedCursor reads the read model: its revision and the committed cursor,
// nil when the model is new.
func (f *growthForwarder) storedCursor(ctx context.Context) (uint64, *clients.FeedCursor, error) {
	page, err := f.core.ReadModel(ctx, f.cfg.Tenant, growthForwarderModel)
	if err != nil {
		return 0, nil, err
	}
	if raw, ok := page.Rows["cursor"]; ok {
		var cursor clients.FeedCursor
		if err := json.Unmarshal(raw, &cursor); err != nil {
			return 0, nil, fmt.Errorf("cursor row: %w", err)
		}
		return page.Revision, &cursor, nil
	}
	return page.Revision, page.Checkpoint, nil
}

func (f *growthForwarder) tick(ctx context.Context) {
	// Re-read every erasure each tick, not only at start: an erasure recorded
	// while the forwarder is behind can sit beyond the page holding that
	// workspace's older events, which would otherwise be sent first.
	if err := f.loadErased(ctx); err != nil {
		log.Printf("[growth] forwarder: erased set read failed: %v", err)
		return
	}
	revision, stored, err := f.storedCursor(ctx)
	if err != nil {
		log.Printf("[growth] forwarder: cursor read failed: %v", err)
		return
	}
	from := stored
	for pages := 0; pages < growthForwarderMaxPages; pages++ {
		page, err := f.core.EventFeed(ctx, clients.FeedRequest{TenantID: f.cfg.Tenant, Prefixes: growthForwardPrefixes, From: from, Limit: growthForwarderPage})
		if errors.Is(err, clients.ErrFeedEpochChanged) {
			log.Printf("[growth] forwarder: feed epoch changed from %d; restarting at position 0", f.erasedEpoch) //nolint:gosec // G706: integer from Core, no string taint
			if err := f.loadErased(ctx); err != nil {
				log.Printf("[growth] forwarder: erased set read failed: %v", err)
				return
			}
			from = nil
			continue
		}
		if err != nil {
			log.Printf("[growth] forwarder: feed read failed: %v", err)
			return
		}
		if !f.reported || len(page.Events) > 0 {
			f.reported = true
			log.Printf("[growth] forwarder: tenant=%s from=%v events=%d cursor=%d/%d head=%d/%d erased=%d", //nolint:gosec // G706: ids and integers from config and Core, no user input
				f.cfg.Tenant, from != nil, len(page.Events), page.Cursor.Epoch, page.Cursor.Position, page.Head.Epoch, page.Head.Position, len(f.erased))
		}
		if page.Cursor.Epoch != f.erasedEpoch {
			if err := f.loadErased(ctx); err != nil {
				log.Printf("[growth] forwarder: erased set read failed: %v", err)
				return
			}
			from = nil
			continue
		}
		if len(page.Events) > 0 {
			// Re-read erasures before each page: one recorded mid-tick may sit
			// beyond this page, behind the workspace's older events in it.
			if err := f.loadErased(ctx); err != nil {
				log.Printf("[growth] forwarder: erased set read failed: %v", err)
				return
			}
			next, ok := f.forward(ctx, page, revision, stored)
			if !ok {
				return
			}
			revision = next
			cp := page.Cursor
			stored = &cp
		}
		cp := page.Cursor
		from = &cp
		if page.CaughtUp {
			return
		}
	}
}

// forward posts one non-empty page and commits its cursor, also when every
// event was skipped. ok is false when the tick must stop.
func (f *growthForwarder) forward(ctx context.Context, page *clients.FeedPage, revision uint64, stored *clients.FeedCursor) (uint64, bool) {
	for _, e := range page.Events {
		if aid, ok := e.Payload["aid"].(string); ok && e.EventType == growth.EventErased {
			f.erased[aid] = true
		}
	}
	batch := make([]map[string]any, 0, len(page.Events))
	for _, e := range page.Events {
		if item, ok := f.mapEvent(e); ok {
			batch = append(batch, item)
		}
	}
	if len(batch) > 0 {
		if err := f.post(ctx, batch); err != nil {
			log.Printf("[growth] forwarder: PostHog batch failed: %v", err)
			return 0, false
		}
	}
	reset := f.resetNext || (stored != nil && stored.Epoch != page.Cursor.Epoch)
	next, err := f.core.CommitReadModel(ctx, f.cfg.Tenant, growthForwarderModel, clients.ReadModelCommit{
		ExpectedRevision: revision,
		Checkpoint:       page.Cursor,
		Ready:            true,
		Reset:            reset,
		Changes:          map[string]any{"cursor": page.Cursor},
	})
	switch {
	case err == nil:
		f.resetNext = false
		return next, true
	case errors.Is(err, clients.ErrReadModelRejected):
		storedEpoch := uint64(0)
		if stored != nil {
			storedEpoch = stored.Epoch
		}
		log.Printf("[growth] forwarder: cursor commit rejected (stored epoch %d, sent epoch %d); next commit resets", storedEpoch, page.Cursor.Epoch) //nolint:gosec // G706: integers only
		f.resetNext = true
	case errors.Is(err, clients.ErrReadModelConflict):
		log.Printf("[growth] forwarder: cursor moved by another forwarder; re-reading next tick")
	default:
		log.Printf("[growth] forwarder: cursor commit failed: %v", err)
	}
	return 0, false
}

// mapEvent builds the PostHog item from the allowlist and runs
// VERIFY(growth_event_shape) on the result. Erased aids and events failing
// the check are skipped.
func (f *growthForwarder) mapEvent(e clients.FeedEvent) (map[string]any, bool) {
	kind := growth.Kind(e.EventType)
	if kind == "" || e.EventType == growth.EventErased {
		return nil, false
	}
	payload := map[string]any{}
	for _, k := range growthPayloadKeys {
		if v, ok := e.Payload[k]; ok {
			payload[k] = v
		}
	}
	if err := growth.CheckShape(e.EventType, e.EntityID, payload, ""); err != nil {
		log.Printf("[growth] forwarder: event %s skipped: %v", e.ID, err)
		return nil, false
	}
	aid, _ := payload["aid"].(string) //nolint:errcheck // CheckShape proved it a string
	if f.erased[aid] {
		return nil, false
	}
	role, _ := payload["traffic_role"].(string) //nolint:errcheck // absent role is production
	if role != growth.TrafficTest {
		role = growth.TrafficProduction
	}
	props := map[string]any{
		"bet":             "allsource",
		"tracking_schema": growthTrackingSchema,
		"traffic_role":    role,
		"analytics_test":  role == growth.TrafficTest,
		"source":          "server",
	}
	for _, k := range []string{"method", "plan_tier", "backfilled"} {
		if v, ok := payload[k]; ok {
			props[k] = v
		}
	}
	if attribution, ok := payload["attribution"].(map[string]any); ok && len(attribution) > 0 {
		setOnce := map[string]any{}
		for k, v := range attribution {
			props[k] = v
			setOnce[k] = v
		}
		if e.EventType == growth.EventSignup {
			props["$set_once"] = setOnce
		}
	}
	event := kind
	if e.EventType == growth.EventSignup {
		event = "signup"
	}
	return map[string]any{
		"event":       event,
		"distinct_id": aid,
		"uuid":        e.ID,
		"timestamp":   payload["occurred_at"],
		"properties":  props,
	}, true
}

func (f *growthForwarder) post(ctx context.Context, batch []map[string]any) error {
	if !strings.HasPrefix(f.cfg.Token, "phc_") {
		return errors.New("POSTHOG_PROJECT_TOKEN is not a project token")
	}
	body, err := json.Marshal(map[string]any{"api_key": f.cfg.Token, "batch": batch})
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, f.cfg.PostHogBatch, bytes.NewReader(body)) //nolint:gosec // G704: fixed PostHog EU endpoint from config
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := f.http.Do(req) //nolint:gosec // G704: operator-configured PostHog endpoint, not user input
	if err != nil {
		return err
	}
	closeResponseBody(resp)
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("status %d", resp.StatusCode)
	}
	return nil
}

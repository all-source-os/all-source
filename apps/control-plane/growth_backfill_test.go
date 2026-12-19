package main

import (
	"bytes"
	"strings"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

func backfillFixture() []clients.TenantResponse {
	created := time.Date(2026, 3, 1, 9, 30, 0, 0, time.UTC)
	withEmail := map[string]any{"email": "someone@example.com"}
	return []clients.TenantResponse{
		{ID: "onboard-someone", CreatedAt: created, Metadata: withEmail},
		{ID: "agent-bot", CreatedAt: created, Metadata: map[string]any{"email": "bot@example.com"}},
		{ID: "ws-0123", CreatedAt: created, Metadata: map[string]any{"subscription": map[string]any{}}},
		{ID: "blank-email", CreatedAt: created, Metadata: map[string]any{"email": "  "}},
		{ID: "growth", CreatedAt: created, Metadata: withEmail},
		{ID: "geo", CreatedAt: created, Metadata: withEmail},
		{ID: "system", CreatedAt: created, Metadata: withEmail},
		{ID: "demo-tenant", IsDemo: true, CreatedAt: created, Metadata: withEmail},
	}
}

func TestGrowthBackfillWritesEligibleTenantsOnce(t *testing.T) {
	t.Setenv("GEO_TENANT_ID", "")
	f := newFakeGrowthCore(t)
	outbox := testGrowthOutbox(f)

	first := growthBackfill(t.Context(), backfillFixture(), outbox, false)
	if first.Counts != (growthBackfillCounts{Eligible: 2, Written: 2}) {
		t.Fatalf("first run: %+v", first.Counts)
	}
	signups := f.Growth(growth.EventSignup)
	if len(signups) != 2 {
		t.Fatalf("signups = %d", len(signups))
	}
	written := map[string]bool{}
	for _, s := range signups {
		p := asMap(t, s["payload"])
		if p["backfilled"] != true || p["events_baseline"] != float64(0) || p["occurred_at"] != "2026-03-01T09:30:00Z" {
			t.Fatalf("backfilled payload: %v", p)
		}
		aid, ok := p["aid"].(string)
		if !ok {
			t.Fatalf("aid missing: %v", p)
		}
		written[aid] = true
	}
	if !written[outbox.AID("onboard-someone")] || !written[outbox.AID("agent-bot")] {
		t.Fatalf("wrong tenants backfilled: %v", written)
	}

	second := growthBackfill(t.Context(), backfillFixture(), outbox, false)
	if second.Counts != (growthBackfillCounts{Eligible: 2, AlreadyWritten: 2}) || len(f.Growth(growth.EventSignup)) != 2 {
		t.Fatalf("second run: %+v, %d signups", second.Counts, len(f.Growth(growth.EventSignup)))
	}
}

func TestGrowthBackfillDryRunWritesNothing(t *testing.T) {
	f := newFakeGrowthCore(t)
	got := growthBackfill(t.Context(), backfillFixture(), testGrowthOutbox(f), true)
	if got.Counts != (growthBackfillCounts{Eligible: 2}) {
		t.Fatalf("dry run counts: %+v", got.Counts)
	}
	if n := len(f.Growth(growth.EventSignup)); n != 0 {
		t.Fatalf("dry run wrote %d", n)
	}
}

func TestGrowthBackfillReport(t *testing.T) {
	var out bytes.Buffer
	reportGrowthBackfill(&out, growthBackfillReport{Counts: growthBackfillCounts{Eligible: 3, Written: 1, AlreadyWritten: 1, Failed: 1}}, true)
	if s := out.String(); !strings.Contains(s, "eligible=3") || !strings.Contains(s, "dry_run=true") || strings.Contains(s, "@") {
		t.Fatalf("report: %q", s)
	}
}

func TestGrowthBackfillArgs(t *testing.T) {
	if dry, err := parseGrowthBackfillArgs([]string{"--dry-run"}); err != nil || !dry {
		t.Fatalf("--dry-run: %v %v", dry, err)
	}
	if dry, err := parseGrowthBackfillArgs(nil); err != nil || dry {
		t.Fatalf("no args: %v %v", dry, err)
	}
	if _, err := parseGrowthBackfillArgs([]string{"--force"}); err == nil {
		t.Fatal("unknown flag accepted")
	}
}

func TestGrowthBackfillMethodFollowsClass(t *testing.T) {
	f := newFakeGrowthCore(t)
	outbox := testGrowthOutbox(f)
	tenants := []clients.TenantResponse{
		backfillFixture()[0],
		{ID: "ws-0123456789abcdef0123456789abcdef", Metadata: map[string]any{"subscription": map[string]any{}}},
	}
	growthBackfill(t.Context(), tenants, outbox, false)
	methods := map[string]any{}
	for _, s := range f.Growth(growth.EventSignup) {
		p := asMap(t, s["payload"])
		aid, ok := p["aid"].(string)
		if !ok {
			t.Fatalf("aid missing: %v", p)
		}
		methods[aid] = p["method"]
	}
	if methods[outbox.AID(tenants[0].ID)] != growth.MethodOnboard {
		t.Fatalf("onboard method = %v", methods[outbox.AID(tenants[0].ID)])
	}
	// The OAuth provider of a pre-release workspace cannot be recovered.
	if m, ok := methods[outbox.AID(tenants[1].ID)]; !ok || m != nil {
		t.Fatalf("oauth workspace method = %v (present=%t), want omitted", m, ok)
	}
}

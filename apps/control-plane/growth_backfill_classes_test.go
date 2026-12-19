package main

import (
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

func TestGrowthBackfillClassifiesEveryCustomerClass(t *testing.T) {
	t.Setenv("GEO_TENANT_ID", "")
	sub := map[string]any{"subscription": map[string]any{"tier": "trial"}}
	cases := []struct {
		name   string
		tenant clients.TenantResponse
		class  string
		method string
	}{
		{"onboard", clients.TenantResponse{ID: "onboard-jane-at-example-com", Metadata: map[string]any{"email": "jane@example.com", "subscription": map[string]any{}}}, backfillClassOnboard, growth.MethodOnboard},
		{"agent named with @", clients.TenantResponse{ID: "agent-bot-at-example-com", Metadata: map[string]any{"agent_type": "claude", "subscription": map[string]any{}}}, backfillClassAgent, growth.MethodAgentRegister},
		{"anonymous trial", clients.TenantResponse{ID: "trial-0123456789abcdef", Metadata: map[string]any{"is_trial": true}}, backfillClassTrial, growth.MethodAgentTrial},
		{"oauth workspace", clients.TenantResponse{ID: "ws-0123456789abcdef0123456789abcdef", Metadata: sub}, backfillClassOAuthWorkspace, ""},
		{"email workspace", clients.TenantResponse{ID: "email-u_8f2KQ", Metadata: sub}, backfillClassEmailWorkspace, growth.MethodEmail},
		{"legacy slug workspace", clients.TenantResponse{ID: "jane-at-example-com", Metadata: sub}, backfillClassLegacy, ""},
	}
	for _, tc := range cases {
		class, method, reason := growthBackfillClass(tc.tenant, "growth")
		if reason != "" || class != tc.class || method != tc.method {
			t.Errorf("%s: got class=%q method=%q excluded=%q, want %q %q", tc.name, class, method, reason, tc.class, tc.method)
		}
	}
}

func TestGrowthBackfillExcludesNonCustomers(t *testing.T) {
	t.Setenv("GEO_TENANT_ID", "")
	email := map[string]any{"email": "x@example.com", "subscription": map[string]any{}}
	cases := []struct {
		tenant clients.TenantResponse
		reason string
	}{
		{clients.TenantResponse{ID: "growth", Metadata: email}, backfillExcludedInternal},
		{clients.TenantResponse{ID: "geo", Metadata: email}, backfillExcludedInternal},
		{clients.TenantResponse{ID: "system", Metadata: email}, backfillExcludedInternal},
		{clients.TenantResponse{ID: "default", Metadata: email}, backfillExcludedInternal},
		{clients.TenantResponse{ID: "demo-at-example-com", IsDemo: true, Metadata: email}, backfillExcludedDemo},
		{clients.TenantResponse{ID: "acme-corp", Metadata: map[string]any{"subscription": map[string]any{}}}, backfillExcludedNoClass},
		{clients.TenantResponse{ID: "email-has-at-sign", Metadata: map[string]any{}}, backfillExcludedNoClass},
		{clients.TenantResponse{ID: "trial-0123456789abcdef", Metadata: map[string]any{}}, backfillExcludedNoClass},
	}
	for _, tc := range cases {
		class, _, reason := growthBackfillClass(tc.tenant, "growth")
		if class != "" || reason != tc.reason {
			t.Errorf("%s: got class=%q reason=%q, want excluded %q", tc.tenant.ID, class, reason, tc.reason)
		}
	}
}

func TestGrowthBackfillMarksSmokeTenantsAsTest(t *testing.T) {
	t.Setenv("GEO_TENANT_ID", "")
	f := newFakeGrowthCore(t)
	outbox := testGrowthOutbox(f)
	tenants := []clients.TenantResponse{
		{ID: "onboard-billing-smoke-1-at-test-all-source-xyz", CreatedAt: time.Now(), Metadata: map[string]any{"email": "billing-smoke-1@test.all-source.xyz"}},
		{ID: "onboard-real-at-example-com", CreatedAt: time.Now(), Metadata: map[string]any{"email": "real@example.com"}},
	}
	report := growthBackfill(t.Context(), tenants, outbox, false)
	if report.Counts.Written != 2 {
		t.Fatalf("written = %+v", report.Counts)
	}
	roles := map[string]string{}
	for _, s := range f.Growth(growth.EventSignup) {
		p := asMap(t, s["payload"])
		aid, ok := p["aid"].(string)
		if !ok {
			t.Fatalf("aid missing: %v", p)
		}
		role, ok := p["traffic_role"].(string)
		if !ok {
			t.Fatalf("traffic_role missing: %v", p)
		}
		roles[aid] = role
	}
	if roles[outbox.AID(tenants[0].ID)] != growth.TrafficTest {
		t.Fatalf("smoke tenant role = %q", roles[outbox.AID(tenants[0].ID)])
	}
	if roles[outbox.AID(tenants[1].ID)] != growth.TrafficProduction {
		t.Fatalf("real tenant role = %q", roles[outbox.AID(tenants[1].ID)])
	}
}

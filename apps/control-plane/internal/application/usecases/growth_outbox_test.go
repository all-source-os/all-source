package usecases

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"sync"
	"testing"
	"time"

	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
)

// growthCoreFake is an httptest Core that keeps growth appends and answers a
// repeated entity with 409, as Core does for expected_version 0.
type growthCoreFake struct {
	mu       sync.Mutex
	appends  []map[string]any
	entities map[string]bool
	fail     bool
	server   *httptest.Server
}

func newGrowthCoreFake(t *testing.T) *growthCoreFake {
	t.Helper()
	f := &growthCoreFake{entities: map[string]bool{}}
	//nolint:errcheck // httptest fake
	f.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/api/v1/events" {
			http.NotFound(w, r)
			return
		}
		body, _ := io.ReadAll(r.Body)
		var req map[string]any
		_ = json.Unmarshal(body, &req)
		f.mu.Lock()
		defer f.mu.Unlock()
		if f.fail {
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		entity, _ := req["entity_id"].(string)
		if f.entities[entity] {
			w.WriteHeader(http.StatusConflict)
			_, _ = w.Write([]byte(`{"error":"version_conflict"}`))
			return
		}
		f.entities[entity] = true
		f.appends = append(f.appends, req)
		_, _ = w.Write([]byte(`{"event_id":"e1"}`))
	}))
	t.Cleanup(f.server.Close)
	return f
}

func (f *growthCoreFake) Appended() []map[string]any {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]map[string]any(nil), f.appends...)
}

func testGrowthConfig() GrowthConfig {
	return GrowthConfig{
		Secret:           []byte("test-growth-secret"),
		Token:            "phc_test",
		Tenant:           "growth",
		TestTenants:      map[string]bool{"internal-tenant": true},
		TestEmailDomains: []string{"test.all-source.xyz"},
		Production:       true,
		PostHogBatch:     "http://posthog.invalid/batch/",
	}
}

func newTestOutbox(f *growthCoreFake) *GrowthOutbox {
	o := NewGrowthOutbox(clients.NewCoreClientWithJWT(f.server.URL, "t"), testGrowthConfig())
	o.now = func() time.Time { return time.Date(2026, 12, 18, 10, 0, 0, 0, time.UTC) }
	return o
}

func TestGrowthConfigFromEnvDisabledWhenUnset(t *testing.T) {
	for _, tc := range []struct{ secret, token string }{{"", "phc_x"}, {"s", ""}, {"", ""}} {
		t.Setenv("GROWTH_ID_SECRET", tc.secret)
		t.Setenv("POSTHOG_PROJECT_TOKEN", tc.token)
		if _, ok := GrowthConfigFromEnv(); ok {
			t.Errorf("secret=%q token=%q: enabled, want disabled", tc.secret, tc.token)
		}
	}
	t.Setenv("GROWTH_ID_SECRET", "s")
	t.Setenv("POSTHOG_PROJECT_TOKEN", "phc_x")
	t.Setenv("GROWTH_TENANT_ID", "")
	t.Setenv("GROWTH_TEST_TENANTS", "a, b")
	cfg, ok := GrowthConfigFromEnv()
	if !ok || cfg.Tenant != "growth" || !cfg.TestTenants["a"] || !cfg.TestTenants["b"] {
		t.Fatalf("enabled config wrong: %+v ok=%v", cfg, ok)
	}
}

func TestNilOutboxIsDisabled(t *testing.T) {
	var o *GrowthOutbox
	if o.Enabled() {
		t.Fatal("nil outbox enabled")
	}
	if got := o.RecordSignup(context.Background(), GrowthSignup{TenantID: "x", Method: growth.MethodEmail}); got != GrowthDisabled {
		t.Fatalf("nil outbox RecordSignup = %v", got)
	}
}

func TestRecordSignupWritesOnceThenAlreadyWritten(t *testing.T) {
	f := newGrowthCoreFake(t)
	o := newTestOutbox(f)
	in := GrowthSignup{
		TenantID:       "onboard-alice-example-com",
		Method:         growth.MethodOnboard,
		EventsBaseline: 7,
		Attribution:    map[string]string{"campaign_source": "github"},
	}
	if got := o.RecordSignup(context.Background(), in); got != GrowthWritten {
		t.Fatalf("first = %v, want written", got)
	}
	if got := o.RecordSignup(context.Background(), in); got != GrowthAlreadyWritten {
		t.Fatalf("second = %v, want already_written", got)
	}
	appends := f.Appended()
	if len(appends) != 1 {
		t.Fatalf("appends = %d, want 1", len(appends))
	}
	req := appends[0]
	aid := "t_i25edhdzggyrkboqwyas5esw6t"
	if req["tenant_id"] != "growth" || req["event_type"] != growth.EventSignup ||
		req["entity_id"] != "growth-signup:"+aid || req["expected_version"] != float64(0) {
		t.Fatalf("request envelope wrong: %v", req)
	}
	p, ok := req["payload"].(map[string]any)
	if !ok {
		t.Fatalf("payload missing: %v", req)
	}
	if p["aid"] != aid || p["method"] != "onboard" || p["plan_tier"] != "trial" ||
		p["events_baseline"] != float64(7) || p["traffic_role"] != "production" ||
		p["backfilled"] != false || p["occurred_at"] != "2026-12-18T10:00:00Z" {
		t.Fatalf("payload wrong: %v", p)
	}
	for _, v := range p {
		if v == in.TenantID {
			t.Fatal("payload carries the tenant id")
		}
	}
}

func TestRecordSignupCoreFailureIsFailed(t *testing.T) {
	f := newGrowthCoreFake(t)
	f.fail = true
	if got := newTestOutbox(f).RecordSignup(context.Background(), GrowthSignup{TenantID: "x", Method: growth.MethodEmail}); got != GrowthFailed {
		t.Fatalf("got %v, want failed", got)
	}
}

func TestShapeFailureIsNotWritten(t *testing.T) {
	f := newGrowthCoreFake(t)
	o := newTestOutbox(f)
	got := o.RecordSignup(context.Background(), GrowthSignup{
		TenantID:    "tenant-x",
		Method:      growth.MethodEmail,
		Attribution: map[string]string{"campaign_source": "a@b.c"},
	})
	if got != GrowthFailed || len(f.Appended()) != 0 {
		t.Fatalf("got %v with %d appends, want failed and none", got, len(f.Appended()))
	}
}

func TestVerifyAppendRefusesOtherTenant(t *testing.T) {
	o := NewGrowthOutbox(nil, testGrowthConfig())
	aid := o.AID("tenant-x")
	zero := uint64(0)
	req := clients.IngestEventRequest{
		EventType:       growth.EventPaid,
		EntityID:        growth.EntityID(growth.EventPaid, aid),
		TenantID:        "tenant-x",
		ExpectedVersion: &zero,
		Payload:         map[string]any{"aid": aid, "occurred_at": "2026-12-18T10:00:00Z"},
	}
	if err := o.verifyAppend(req, "tenant-x"); err == nil {
		t.Fatal("append to a customer tenant admitted")
	}
	req.TenantID = "growth"
	if err := o.verifyAppend(req, "tenant-x"); err != nil {
		t.Fatalf("append to growth tenant refused: %v", err)
	}
	req.ExpectedVersion = nil
	if err := o.verifyAppend(req, "tenant-x"); err == nil {
		t.Fatal("append without expected_version 0 admitted")
	}
}

func TestTrafficRole(t *testing.T) {
	o := NewGrowthOutbox(nil, testGrowthConfig())
	if o.TrafficRole("t", false, "real@example.com") != growth.TrafficProduction {
		t.Fatal("production tenant not production")
	}
	if o.TrafficRole("t", true, "") != growth.TrafficTest {
		t.Fatal("analytics_test ignored")
	}
	if o.TrafficRole("internal-tenant", false, "") != growth.TrafficTest {
		t.Fatal("GROWTH_TEST_TENANTS ignored")
	}
	if o.TrafficRole("t", false, "billing-smoke-1@Test.All-Source.xyz") != growth.TrafficTest {
		t.Fatal("GROWTH_TEST_EMAIL_DOMAINS ignored")
	}
	if o.TrafficRole("t", false, "x@nottest.all-source.xyz") != growth.TrafficProduction {
		t.Fatal("suffix match must not count as a test domain")
	}
	cfg := testGrowthConfig()
	cfg.Production = false
	if NewGrowthOutbox(nil, cfg).TrafficRole("t", false, "") != growth.TrafficTest {
		t.Fatal("non-production environment not test")
	}
}

func TestGrowthConfigTestEmailDomainsDefault(t *testing.T) {
	t.Setenv("GROWTH_ID_SECRET", "s")
	t.Setenv("POSTHOG_PROJECT_TOKEN", "phc_x")
	cfg, ok := GrowthConfigFromEnv()
	if !ok || len(cfg.TestEmailDomains) != 1 || cfg.TestEmailDomains[0] != "test.all-source.xyz" {
		t.Fatalf("default test domains = %v", cfg.TestEmailDomains)
	}
	t.Setenv("GROWTH_TEST_EMAIL_DOMAINS", " QA.example.com , ")
	cfg, _ = GrowthConfigFromEnv()
	if len(cfg.TestEmailDomains) != 1 || cfg.TestEmailDomains[0] != "qa.example.com" {
		t.Fatalf("configured test domains = %v", cfg.TestEmailDomains)
	}
}

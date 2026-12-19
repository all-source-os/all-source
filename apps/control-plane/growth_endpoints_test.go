package main

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/application/usecases"
	"github.com/allsource/control-plane/internal/domain/entities"
	"github.com/allsource/control-plane/internal/domain/growth"
	"github.com/allsource/control-plane/internal/infrastructure/clients"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// fakeGrowthCore is an httptest Core: growth appends answer 409 on a
// repeated entity as Core does for expected_version 0, and the config and
// tenant routes the signup paths use keep just enough state.
type fakeGrowthCore struct {
	mu        sync.Mutex
	appends   []map[string]any
	entities  map[string]bool
	configs   map[string]json.RawMessage
	tenants   map[string]bool
	fail      bool
	failQuery bool
	server    *httptest.Server
}

func newFakeGrowthCore(t *testing.T) *fakeGrowthCore {
	t.Helper()
	f := &fakeGrowthCore{entities: map[string]bool{}, configs: map[string]json.RawMessage{}, tenants: map[string]bool{}}
	f.server = httptest.NewServer(http.HandlerFunc(f.serve))
	t.Cleanup(f.server.Close)
	return f
}

//nolint:errcheck // httptest fake; write failures surface as test assertions
func (f *fakeGrowthCore) serve(w http.ResponseWriter, r *http.Request) {
	body, _ := io.ReadAll(r.Body)
	var req map[string]any
	_ = json.Unmarshal(body, &req)
	f.mu.Lock()
	defer f.mu.Unlock()
	w.Header().Set("Content-Type", "application/json")
	switch {
	case r.URL.Path == "/api/v1/events/query" && r.Method == http.MethodGet:
		if f.failQuery {
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		entity := r.URL.Query().Get("entity_id")
		events := []map[string]any{}
		if r.URL.Query().Get("tenant_id") == "growth" && f.entities[entity] {
			events = append(events, map[string]any{"id": "e1", "entity_id": entity})
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"events": events, "count": len(events), "total_count": len(events)})
	case r.URL.Path == "/api/v1/events":
		f.event(w, req)
	case r.URL.Path == "/api/v1/config/conditional/set":
		key, _ := req["key"].(string)
		if _, ok := f.configs[key]; ok {
			w.WriteHeader(http.StatusConflict)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "Concurrency error: Configuration precondition failed"})
			return
		}
		value, _ := json.Marshal(req["value"])
		f.configs[key] = value
		_ = json.NewEncoder(w).Encode(map[string]any{"key": key, "saved": true, "revision": "r1"})
	case strings.HasPrefix(r.URL.Path, "/api/v1/config/") && r.Method == http.MethodGet:
		key := strings.TrimPrefix(r.URL.Path, "/api/v1/config/")
		value, ok := f.configs[key]
		if !ok {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"key": key, "value": value})
	case r.URL.Path == "/api/v1/tenants" && r.Method == http.MethodPost:
		id, _ := req["id"].(string)
		if f.tenants[id] {
			w.WriteHeader(http.StatusConflict)
			_, _ = w.Write([]byte("Tenant already exists: " + id))
			return
		}
		f.tenants[id] = true
		w.WriteHeader(http.StatusCreated)
		_ = json.NewEncoder(w).Encode(map[string]any{"id": id})
	case strings.HasPrefix(r.URL.Path, "/api/v1/tenants/") && r.Method == http.MethodGet:
		id := strings.TrimPrefix(r.URL.Path, "/api/v1/tenants/")
		if !f.tenants[id] {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"id": id, "metadata": map[string]any{
			"subscription": map[string]any{"status": "active"}, "quotas": map[string]any{"events_quota": 1},
		}})
	default:
		_, _ = w.Write([]byte(`{}`))
	}
}

//nolint:errcheck // httptest fake
func (f *fakeGrowthCore) event(w http.ResponseWriter, req map[string]any) {
	eventType, _ := req["event_type"].(string)
	if !strings.HasPrefix(eventType, "growth.") {
		_, _ = w.Write([]byte(`{"event_id":"e0"}`))
		return
	}
	if f.fail {
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	entity, _ := req["entity_id"].(string)
	if f.entities[entity] {
		w.WriteHeader(http.StatusConflict)
		return
	}
	f.entities[entity] = true
	f.appends = append(f.appends, req)
	_, _ = w.Write([]byte(`{"event_id":"e1"}`))
}

func (f *fakeGrowthCore) Growth(eventType string) []map[string]any {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []map[string]any
	for _, a := range f.appends {
		if a["event_type"] == eventType {
			out = append(out, a)
		}
	}
	return out
}

func testGrowthOutbox(f *fakeGrowthCore) *usecases.GrowthOutbox {
	return usecases.NewGrowthOutbox(clients.NewCoreClientWithJWT(f.server.URL, "t"), usecases.GrowthConfig{
		Secret: []byte("test-growth-secret"), Token: "phc_test", Tenant: "growth",
		TestTenants: map[string]bool{}, TestEmailDomains: []string{"test.all-source.xyz"}, Production: true,
	})
}

func tenantToken(t *testing.T, client *AuthClient, tenant, role string) string {
	t.Helper()
	token, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.MapClaims{"sub": "user-1", "tenant_id": tenant, "role": role,
		"iat": time.Now().Unix(), "exp": time.Now().Add(time.Hour).Unix()}).SignedString([]byte(client.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	return token
}

func growthRouter(cp *ControlPlane) *gin.Engine {
	gin.SetMode(gin.TestMode)
	router := gin.New()
	router.Use(AuthMiddleware(cp.authClient))
	router.GET("/api/v1/growth/analytics-id", RequirePermission(entities.PermissionRead), cp.GrowthAnalyticsIDHandler)
	admin := router.Group("/api/v1/admin")
	admin.Use(httphandlers.AdminAuthMiddleware(cp.authClient.jwtSecret))
	admin.POST("/tenants/:id/growth-erasure", cp.GrowthErasureHandler)
	return router
}

func growthRequest(t *testing.T, router *gin.Engine, bearer, method, path string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequestWithContext(t.Context(), method, path, nil)
	if bearer != "" {
		req.Header.Set("Authorization", "Bearer "+bearer)
	}
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	return rec
}

func TestAnalyticsIDReturnsOnlyTheCallersAID(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	router := growthRouter(cp)
	token := tenantToken(t, cp.authClient, "onboard-alice-example-com", "developer")

	for _, path := range []string{
		"/api/v1/growth/analytics-id",
		"/api/v1/growth/analytics-id?tenant_id=other-tenant",
		"/api/v1/growth/analytics-id?tenant=other-tenant",
	} {
		rec := growthRequest(t, router, token, http.MethodGet, path)
		if rec.Code != http.StatusOK {
			t.Fatalf("%s: %d %s", path, rec.Code, rec.Body)
		}
		var body map[string]string
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		if body["analytics_id"] != "t_i25edhdzggyrkboqwyas5esw6t" || len(body) != 1 {
			t.Fatalf("%s: body %v", path, body)
		}
		if rec.Header().Get("Cache-Control") != "no-store" {
			t.Fatalf("%s: analytics id cacheable", path)
		}
	}
}

func TestAnalyticsIDRequiresAuthentication(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	if rec := growthRequest(t, growthRouter(cp), "", http.MethodGet, "/api/v1/growth/analytics-id"); rec.Code != http.StatusUnauthorized {
		t.Fatalf("unauthenticated: %d %s", rec.Code, rec.Body)
	}
}

func TestAnalyticsIDDisabledOutbox(t *testing.T) {
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", "http://127.0.0.1:1")}
	token := tenantToken(t, cp.authClient, "tenant-x", "developer")
	if rec := growthRequest(t, growthRouter(cp), token, http.MethodGet, "/api/v1/growth/analytics-id"); rec.Code != http.StatusServiceUnavailable {
		t.Fatalf("disabled outbox: %d %s", rec.Code, rec.Body)
	}
}

func TestGrowthErasureIsAdminOnlyAndAppendsOnce(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	router := growthRouter(cp)
	path := "/api/v1/admin/tenants/onboard-alice-example-com/growth-erasure"

	developer := tenantToken(t, cp.authClient, "onboard-alice-example-com", "developer")
	if rec := growthRequest(t, router, developer, http.MethodPost, path); rec.Code != http.StatusForbidden {
		t.Fatalf("tenant user erasing: %d %s", rec.Code, rec.Body)
	}
	if rec := growthRequest(t, router, "", http.MethodPost, path); rec.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous erasing: %d %s", rec.Code, rec.Body)
	}
	if n := len(f.Growth(growth.EventErased)); n != 0 {
		t.Fatalf("refused requests appended %d events", n)
	}

	operator := operatorToken(t, cp.authClient)
	for i, want := range []string{"written", "already_written"} {
		rec := growthRequest(t, router, operator, http.MethodPost, path)
		if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), want) {
			t.Fatalf("erasure %d: %d %s", i, rec.Code, rec.Body)
		}
	}
	erased := f.Growth(growth.EventErased)
	if len(erased) != 1 {
		t.Fatalf("erased events = %d, want 1", len(erased))
	}
	if erased[0]["entity_id"] != "growth-erased:t_i25edhdzggyrkboqwyas5esw6t" || erased[0]["tenant_id"] != "growth" {
		t.Fatalf("erasure envelope: %v", erased[0])
	}
}

func TestAnalyticsIDRefusedAfterErasure(t *testing.T) {
	f := newFakeGrowthCore(t)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	router := growthRouter(cp)
	token := tenantToken(t, cp.authClient, "onboard-alice-example-com", "developer")
	if rec := growthRequest(t, router, operatorToken(t, cp.authClient), http.MethodPost,
		"/api/v1/admin/tenants/onboard-alice-example-com/growth-erasure"); rec.Code != http.StatusOK {
		t.Fatalf("erasure: %d %s", rec.Code, rec.Body)
	}
	rec := growthRequest(t, router, token, http.MethodGet, "/api/v1/growth/analytics-id")
	if rec.Code != http.StatusGone || strings.Contains(rec.Body.String(), "t_") {
		t.Fatalf("erased tenant got its analytics id back: %d %s", rec.Code, rec.Body)
	}
	other := tenantToken(t, cp.authClient, "onboard-bob-example-com", "developer")
	if rec := growthRequest(t, router, other, http.MethodGet, "/api/v1/growth/analytics-id"); rec.Code != http.StatusOK {
		t.Fatalf("another tenant refused: %d %s", rec.Code, rec.Body)
	}
}

func TestAnalyticsIDFailsClosedWhenErasureUnknown(t *testing.T) {
	f := newFakeGrowthCore(t)
	f.failQuery = true
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	token := tenantToken(t, cp.authClient, "onboard-alice-example-com", "developer")
	rec := growthRequest(t, growthRouter(cp), token, http.MethodGet, "/api/v1/growth/analytics-id")
	if rec.Code != http.StatusServiceUnavailable || strings.Contains(rec.Body.String(), "t_") {
		t.Fatalf("unknown erasure state served an id: %d %s", rec.Code, rec.Body)
	}
}

func TestGrowthErasureCoreFailure(t *testing.T) {
	f := newFakeGrowthCore(t)
	f.fail = true
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	rec := growthRequest(t, growthRouter(cp), operatorToken(t, cp.authClient), http.MethodPost, "/api/v1/admin/tenants/tenant-x/growth-erasure")
	if rec.Code != http.StatusBadGateway {
		t.Fatalf("core failure: %d %s", rec.Code, rec.Body)
	}
}

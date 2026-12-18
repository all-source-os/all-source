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

// fakeGrowthCore is an httptest Core keeping growth appends; a repeated
// entity answers 409 as Core does for expected_version 0.
type fakeGrowthCore struct {
	mu       sync.Mutex
	appends  []map[string]any
	entities map[string]bool
	fail     bool
	server   *httptest.Server
}

func newFakeGrowthCore(t *testing.T) *fakeGrowthCore {
	t.Helper()
	f := &fakeGrowthCore{entities: map[string]bool{}}
	f.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		var req map[string]any
		_ = json.Unmarshal(body, &req)
		eventType, _ := req["event_type"].(string)
		if r.URL.Path != "/api/v1/events" || !strings.HasPrefix(eventType, "growth.") {
			_, _ = w.Write([]byte(`{}`))
			return
		}
		f.mu.Lock()
		defer f.mu.Unlock()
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
	}))
	t.Cleanup(f.server.Close)
	return f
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
		TestTenants: map[string]bool{}, Production: true,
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

func TestGrowthErasureCoreFailure(t *testing.T) {
	f := newFakeGrowthCore(t)
	f.fail = true
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", f.server.URL), growth: testGrowthOutbox(f)}
	rec := growthRequest(t, growthRouter(cp), operatorToken(t, cp.authClient), http.MethodPost, "/api/v1/admin/tenants/tenant-x/growth-erasure")
	if rec.Code != http.StatusBadGateway {
		t.Fatalf("core failure: %d %s", rec.Code, rec.Body)
	}
}

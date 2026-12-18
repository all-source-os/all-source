package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// Ids the create handler would accept but owner invitations or the
// client-key routes refuse once the tenant exists.
func TestOperatorCreateTenantRefusesIDsLaterRoutesRefuse(t *testing.T) {
	gin.SetMode(gin.TestMode)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", "http://127.0.0.1:1")}
	router := gin.New()
	admin := router.Group("/api/v1/admin")
	admin.Use(httphandlers.AdminAuthMiddleware(cp.authClient.jwtSecret))
	admin.POST("/tenants", MaxBodySize(16*1024), cp.operatorCreateTenant)
	operator := operatorToken(t, cp.authClient)
	for _, id := range []string{"acme.io", "svc:prod", "-lead", "_lead", "a b", "a/b", "", strings.Repeat("é", 100), strings.Repeat("x", 129)} {
		body, err := json.Marshal(map[string]string{"id": id, "name": "n"})
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/api/v1/admin/tenants", strings.NewReader(string(body)))
		req.Header.Set("Authorization", "Bearer "+operator)
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, req)
		if recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_tenant" {
			t.Fatalf("id %q: %d %s", id, recorder.Code, recorder.Body)
		}
	}
}

// The operator creates a tenant through the router main.go mounts, so the
// admin middleware and the egress exemption of /api/v1/admin/ are both real.
func TestOperatorCreatesTenantAgainstCore(t *testing.T) {
	core := newWorkspaceCore(t)
	t.Setenv("CORE_SERVICE_URL", core.url)
	t.Setenv("JWT_SECRET", workspaceTestSecret)
	t.Setenv("AUDIT_LOG_PATH", filepath.Join(t.TempDir(), "audit.log"))
	cp, err := NewControlPlane(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	operator := operatorToken(t, cp.authClient)
	developer, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.MapClaims{"sub": "dev-1", "tenant_id": "acme", "role": "developer",
		"iat": time.Now().Unix(), "exp": time.Now().Add(time.Hour).Unix()}).SignedString([]byte(workspaceTestSecret))
	if err != nil {
		t.Fatal(err)
	}
	do := func(bearer, method, path, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+bearer)
		req.Header.Set("Content-Type", "application/json")
		recorder := httptest.NewRecorder()
		cp.router.ServeHTTP(recorder, req)
		return recorder
	}
	body := `{"id":"ready-play-days","name":"Ready Play Days"}`

	if recorder := do(developer, http.MethodPost, "/api/v1/admin/tenants", body); recorder.Code != http.StatusForbidden {
		t.Fatalf("a non-operator created a tenant: %d %s", recorder.Code, recorder.Body)
	}
	recorder := do(operator, http.MethodPost, "/api/v1/admin/tenants", body)
	var created struct {
		ID   string `json:"id"`
		Name string `json:"name"`
	}
	if recorder.Code != http.StatusCreated || json.Unmarshal(recorder.Body.Bytes(), &created) != nil || created.ID != "ready-play-days" {
		t.Fatalf("operator create: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := do(operator, http.MethodPost, "/api/v1/admin/tenants", `{"id":"acme.io","name":"Acme"}`); recorder.Code != http.StatusBadRequest {
		t.Fatalf("an id owner invitations refuse: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := do(operator, http.MethodPost, "/api/v1/admin/tenants", body); recorder.Code != http.StatusConflict {
		t.Fatalf("a taken id: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := do(operator, http.MethodGet, "/api/v1/admin/tenants/ready-play-days", ""); recorder.Code != http.StatusOK || !strings.Contains(recorder.Body.String(), "Ready Play Days") {
		t.Fatalf("the created tenant's detail: %d %s", recorder.Code, recorder.Body)
	}
}

func TestOperatorCreateStampsFreePlanOnlyWhenAbsent(t *testing.T) {
	for body, want := range map[string]string{
		`{"id":"a","name":"A"}`:                                                   "free",
		`{"id":"a","name":"A","metadata":null}`:                                   "free",
		`{"id":"a","name":"A","metadata":{"home":"x"}}`:                           "free",
		`{"id":"a","name":"A","metadata":{"subscription":{"tier":"enterprise"}}}`: "enterprise",
	} {
		out, err := withDefaultSubscription([]byte(body))
		if err != nil {
			t.Fatalf("%s: %v", body, err)
		}
		var got struct {
			Metadata struct {
				Subscription struct{ Tier, Status string } `json:"subscription"`
			} `json:"metadata"`
		}
		if json.Unmarshal(out, &got) != nil || got.Metadata.Subscription.Tier != want {
			t.Fatalf("%s -> %s", body, out)
		}
	}
	if _, err := withDefaultSubscription([]byte(`{"id":"a","metadata":[1]}`)); err == nil {
		t.Fatal("a non-object metadata was accepted")
	}
}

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
	"github.com/google/uuid"

	"github.com/allsource/control-plane/internal"
	"github.com/allsource/control-plane/internal/application/usecases"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

// Every refusal happens before a store is read, so the use case runs without one.
func TestOperatorSetTenantPlanRefusals(t *testing.T) {
	gin.SetMode(gin.TestMode)
	cp := &ControlPlane{
		authClient: NewAuthClient("synthetic-secret", "http://127.0.0.1:1"),
		container:  &internal.Container{SetTenantPlanUC: usecases.NewSetTenantPlanUseCase(nil, nil, nil, nil)},
	}
	router := gin.New()
	admin := router.Group("/api/v1/admin")
	admin.Use(httphandlers.AdminAuthMiddleware(cp.authClient.jwtSecret))
	admin.PUT("/tenants/:id/plan", MaxBodySize(4*1024), cp.operatorSetTenantPlan)
	operator := operatorToken(t, cp.authClient)
	developer, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.MapClaims{"sub": "dev-1", "tenant_id": "acme", "role": "developer",
		"iat": time.Now().Unix(), "exp": time.Now().Add(time.Hour).Unix()}).SignedString([]byte(cp.authClient.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	put := func(bearer, tenant, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequestWithContext(t.Context(), http.MethodPut, "/api/v1/admin/tenants/"+tenant+"/plan", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+bearer)
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, req)
		return recorder
	}
	if recorder := put(developer, "acme", `{"tier":"indie"}`); recorder.Code != http.StatusForbidden {
		t.Fatalf("non-operator: %d %s", recorder.Code, recorder.Body)
	}
	for _, tenant := range []string{"acme.io", "-lead", "svc:prod"} {
		if recorder := put(operator, tenant, `{"tier":"indie"}`); recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_tenant" {
			t.Fatalf("tenant %q: %d %s", tenant, recorder.Code, recorder.Body)
		}
	}
	for _, body := range []string{
		`{"tier":"gold"}`,
		`{"tier":"enterprise"}`,
		`{"tier":"indie","status":"paused"}`,
		`{"tier":"enterprise","egress_included_bytes":100000000000001}`,
	} {
		if recorder := put(operator, "acme", body); recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_plan" {
			t.Fatalf("body %s: %d %s", body, recorder.Code, recorder.Body)
		}
	}
	for _, body := range []string{`{"tier":"enterprise","egress_included_bytes":-1}`, `{"tier":"indie","extra":1}`, `not json`} {
		if recorder := put(operator, "acme", body); recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_request" {
			t.Fatalf("body %s: %d %s", body, recorder.Code, recorder.Body)
		}
	}
}

// An operator-created tenant reads at once on free, and an enterprise tenant
// Core cannot fund from its plan table reads once the plan route configures
// an explicit allowance.
func TestOperatorSetsTenantPlanAgainstCore(t *testing.T) {
	core := newWorkspaceCore(t)
	t.Setenv("CORE_SERVICE_URL", core.url)
	t.Setenv("JWT_SECRET", workspaceTestSecret)
	t.Setenv("AUDIT_LOG_PATH", filepath.Join(t.TempDir(), "audit.log"))
	cp, err := NewControlPlane(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	coreAdmin := core.controlPlane(t, core.url).client
	operator := operatorToken(t, cp.authClient)
	do := func(method, path, body string) *httptest.ResponseRecorder {
		req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+operator)
		req.Header.Set("Content-Type", "application/json")
		recorder := httptest.NewRecorder()
		cp.router.ServeHTTP(recorder, req)
		return recorder
	}
	reserve := func(tenant string) int {
		response, err := coreAdmin.R().SetContext(t.Context()).SetBody(map[string]any{"operation": "reserve", "id": uuid.NewString()}).
			Post("/api/v1/tenants/" + tenant + "/egress")
		if err != nil {
			t.Fatal("Core egress request failed")
		}
		return response.StatusCode()
	}
	includedBytes := func(tenant string) float64 {
		snapshot := workspaceJSON(t, coreAdmin, http.MethodGet, "/api/v1/tenants/"+tenant+"/egress", nil, http.StatusOK)
		value, _ := workspaceMap(t, snapshot["snapshot"])["included_bytes"].(float64) //nolint:errcheck
		return value
	}

	if recorder := do(http.MethodPost, "/api/v1/admin/tenants", `{"id":"fresh","name":"Fresh"}`); recorder.Code != http.StatusCreated {
		t.Fatalf("create: %d %s", recorder.Code, recorder.Body)
	}
	if status := reserve("fresh"); status != http.StatusOK {
		t.Fatalf("an operator-created tenant cannot read: reserve %d", status)
	}
	if got := includedBytes("fresh"); got != 1e9 {
		t.Fatalf("fresh included_bytes %v, want the free allowance", got)
	}

	body := `{"id":"ready-play-days","name":"Ready Play Days","metadata":{"subscription":{"tier":"enterprise","status":"active"}}}`
	if recorder := do(http.MethodPost, "/api/v1/admin/tenants", body); recorder.Code != http.StatusCreated {
		t.Fatalf("create enterprise: %d %s", recorder.Code, recorder.Body)
	}
	if status := reserve("ready-play-days"); status != http.StatusServiceUnavailable {
		t.Fatalf("enterprise without an allowance: reserve %d, want 503", status)
	}
	if recorder := do(http.MethodPut, "/api/v1/admin/tenants/ready-play-days/plan", `{"tier":"enterprise"}`); recorder.Code != http.StatusBadRequest {
		t.Fatalf("enterprise without bytes: %d %s", recorder.Code, recorder.Body)
	}
	recorder := do(http.MethodPut, "/api/v1/admin/tenants/ready-play-days/plan", `{"tier":"enterprise","egress_included_bytes":100000000000}`)
	var result struct {
		Subscription struct{ Tier, Status string } `json:"subscription"`
		Egress       struct{ Configured bool }     `json:"egress"`
		UpdatedBy    string                        `json:"updated_by"`
	}
	if recorder.Code != http.StatusOK || json.Unmarshal(recorder.Body.Bytes(), &result) != nil ||
		result.Subscription.Tier != "enterprise" || !result.Egress.Configured || result.UpdatedBy != "operator:operator-1" {
		t.Fatalf("set plan: %d %s", recorder.Code, recorder.Body)
	}
	if status := reserve("ready-play-days"); status != http.StatusOK {
		t.Fatalf("enterprise with an allowance: reserve %d", status)
	}
	if got := includedBytes("ready-play-days"); got != 1e11 {
		t.Fatalf("ready-play-days included_bytes %v, want 100 GB", got)
	}
	detail := do(http.MethodGet, "/api/v1/admin/tenants/ready-play-days", "")
	if detail.Code != http.StatusOK || !strings.Contains(detail.Body.String(), `"enterprise"`) {
		t.Fatalf("detail after plan: %d %s", detail.Code, detail.Body)
	}
	if recorder := do(http.MethodPut, "/api/v1/admin/tenants/nobody/plan", `{"tier":"free"}`); recorder.Code != http.StatusNotFound {
		t.Fatalf("missing tenant: %d %s", recorder.Code, recorder.Body)
	}
}

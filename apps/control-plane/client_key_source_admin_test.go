package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

func clientKeySourceAdminRouter(cp *ControlPlane, router *gin.Engine) {
	admin := router.Group("/api/v1/admin")
	admin.Use(httphandlers.AdminAuthMiddleware(cp.authClient.jwtSecret))
	cp.registerClientKeySourceAdminRoutes(admin)
}

func adminSourceRequest(t *testing.T, router *gin.Engine, bearer, method, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+bearer)
	req.Header.Set("Content-Type", "application/json")
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, req)
	return recorder
}

// The operator routes refuse before touching the store, so no Core is needed.
func TestOperatorClientKeySourceRefusals(t *testing.T) {
	gin.SetMode(gin.TestMode)
	cp := &ControlPlane{authClient: NewAuthClient("synthetic-secret", "http://127.0.0.1:1")}
	router := gin.New()
	clientKeySourceAdminRouter(cp, router)
	operator := operatorToken(t, cp.authClient)
	developer, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.MapClaims{"sub": "dev-1", "tenant_id": "ready-play-days", "role": "developer",
		"iat": time.Now().Unix(), "exp": time.Now().Add(time.Hour).Unix()}).SignedString([]byte(cp.authClient.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	path := "/api/v1/admin/tenants/ready-play-days/client-key-source"
	valid := `{"jwks_uri":"https://readyplaydays.com/api/.well-known/jwks.json","client_id":"ready-play-days-api","scopes":["events:read"],"revoke_missing":false}`

	for _, route := range []struct{ method, path, body string }{
		{http.MethodPut, path, valid},
		{http.MethodPost, path + "/sync", ""},
	} {
		if recorder := adminSourceRequest(t, router, developer, route.method, route.path, route.body); recorder.Code != http.StatusForbidden {
			t.Fatalf("%s %s by a non-operator: %d %s", route.method, route.path, recorder.Code, recorder.Body)
		}
	}

	for name, c := range map[string]struct {
		path, body, code string
	}{
		"missing revoke_missing": {path, `{"jwks_uri":"https://example.com/jwks","client_id":"c","scopes":["events:read"]}`, "invalid_request"},
		"unknown field":          {path, `{"jwks_uri":"https://example.com/jwks","client_id":"c","scopes":["events:read"],"revoke_missing":false,"x":1}`, "invalid_request"},
		"http":                   {path, `{"jwks_uri":"http://example.com/jwks","client_id":"c","scopes":["events:read"],"revoke_missing":false}`, "invalid_source"},
		"ip literal":             {path, `{"jwks_uri":"https://10.0.0.1/jwks","client_id":"c","scopes":["events:read"],"revoke_missing":false}`, "invalid_source"},
		"unknown scope":          {path, `{"jwks_uri":"https://example.com/jwks","client_id":"c","scopes":["root"],"revoke_missing":false}`, "invalid_scopes"},
		"bad tenant":             {"/api/v1/admin/tenants/Bad%20Tenant/client-key-source", valid, "invalid_tenant"},
	} {
		recorder := adminSourceRequest(t, router, operator, http.MethodPut, c.path, c.body)
		if recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != c.code {
			t.Fatalf("%s: %d %s", name, recorder.Code, recorder.Body)
		}
	}
}

func TestOperatorClientKeySourceAgainstCore(t *testing.T) {
	s := newSelfServeStack(t)
	s.cp.registerClientKeySourceRoutes(s.router.Group("/api/v1/tenants"))
	clientKeySourceAdminRouter(s.cp, s.router)
	operator := operatorToken(t, s.cp.authClient)
	server := newJWKSServer(t)
	s.cp.jwks = server.fetcher(func(netip.Addr) bool { return true })
	path := "/api/v1/admin/tenants/" + selfServeTenant + "/client-key-source"

	body := fmt.Sprintf(`{"jwks_uri":%q,"client_id":%q,"scopes":["events:read","events:write"],"revoke_missing":true}`, server.uri(t), assertedClient)
	if recorder := adminSourceRequest(t, s.router, operator, http.MethodPut, path, body); recorder.Code != http.StatusOK {
		t.Fatalf("operator put source: %d %s", recorder.Code, recorder.Body)
	}
	var got struct {
		Source clientKeySource `json:"source"`
	}
	recorder := adminSourceRequest(t, s.router, operator, http.MethodGet, path, "")
	if recorder.Code != http.StatusOK || json.Unmarshal(recorder.Body.Bytes(), &got) != nil ||
		got.Source.UpdatedBy != "operator:operator-1" || !got.Source.RevokeMissing || got.Source.ClientID != assertedClient {
		t.Fatalf("stored source: %d %s", recorder.Code, recorder.Body)
	}
	owner := s.session(t, selfServeOwner, selfServeTenant, nil)
	if recorder := s.do(t, owner, http.MethodGet, "/api/v1/tenants/"+selfServeTenant+"/client-key-source", "", nil); !strings.Contains(recorder.Body.String(), "operator:operator-1") {
		t.Fatalf("the owner reads the operator's source: %d %s", recorder.Code, recorder.Body)
	}

	key := newClientKeyFixture(t)
	server.serve(http.StatusOK, jwksDocument(t, jwksKey(key, nil)))
	if result := syncResult(t, adminSourceRequest(t, s.router, operator, http.MethodPost, path+"/sync", "")); result.Outcome != "ok" || len(result.Registered) != 1 || result.Registered[0] != key.kid {
		t.Fatalf("operator sync: %+v", result)
	}
	if recorder := s.do(t, tenantAssertion(t, key), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("a key synced by the operator authenticates: %d %s", recorder.Code, recorder.Body)
	}
	// Owner and operator share one on-demand spacing per tenant.
	if recorder := s.do(t, owner, http.MethodPost, "/api/v1/tenants/"+selfServeTenant+"/client-key-source/sync", "", nil); recorder.Code != http.StatusTooManyRequests {
		t.Fatalf("owner sync right after an operator sync: %d", recorder.Code)
	}

	if recorder := adminSourceRequest(t, s.router, operator, http.MethodDelete, path, ""); recorder.Code != http.StatusOK {
		t.Fatalf("operator delete: %d %s", recorder.Code, recorder.Body)
	}
}

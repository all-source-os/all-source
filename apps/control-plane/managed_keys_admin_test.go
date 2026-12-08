package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"log"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain"
	httphandlers "github.com/allsource/control-plane/internal/interfaces/http"
)

const issuedTenant = "onboard-placeholder-example-com"

// apiKeyCore stores ingested apikey events and serves them back as the
// retained-entity page the key authority reads.
type apiKeyCore struct {
	mu       sync.Mutex
	events   []map[string]any
	ingested []map[string]any
	fail     bool
	server   *httptest.Server
}

func newAPIKeyCore(t *testing.T) *apiKeyCore {
	t.Helper()
	core := &apiKeyCore{}
	core.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		core.mu.Lock()
		defer core.mu.Unlock()
		if core.fail {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		if r.Method == http.MethodPost {
			var event map[string]any
			if err := json.NewDecoder(r.Body).Decode(&event); err != nil {
				t.Error(err)
			}
			core.ingested = append(core.ingested, event)
			core.events = append(core.events, map[string]any{"id": "event-" + time.Now().Format(time.RFC3339Nano), "tenant_id": event["tenant_id"],
				"entity_id": event["entity_id"], "event_type": event["event_type"], "timestamp": time.Now().UTC().Format(time.RFC3339Nano),
				"version": len(core.events) + 1, "payload": event["payload"]})
			if _, err := w.Write([]byte(`{"event_id":"ack"}`)); err != nil {
				t.Error(err)
			}
			return
		}
		tenant := r.URL.Query().Get("tenant_id")
		page := map[string]any{"events": core.events, "count": len(core.events), "total_count": len(core.events), "has_more": false,
			"entity_version": len(core.events), "archive_integrity": map[string]any{"protocol": "retained-entity-v1", "tenant_id": tenant, "entity_id": "apikey:" + tenant}}
		if err := json.NewEncoder(w).Encode(page); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(core.server.Close)
	return core
}

func managedKeyAdminRequest(t *testing.T, client *AuthClient, tenantExists func(string) error, bearer, body string) *httptest.ResponseRecorder {
	t.Helper()
	return managedKeyAdminCall(t, client, tenantExists, bearer, http.MethodPost, "/api/v1/admin/tenants/"+issuedTenant+"/api-keys", body)
}

func managedKeyAdminCall(t *testing.T, client *AuthClient, tenantExists func(string) error, bearer, method, path, body string) *httptest.ResponseRecorder {
	t.Helper()
	gin.SetMode(gin.TestMode)
	router := gin.New()
	admin := router.Group("/api/v1/admin")
	admin.Use(httphandlers.AdminAuthMiddleware(client.jwtSecret))
	registerManagedKeyRoutes(admin, client, tenantExists)
	req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+bearer)
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, req)
	return recorder
}

func tenantFound(string) error { return nil }

func bearerRequest(t *testing.T, client *AuthClient, token string) *httptest.ResponseRecorder {
	t.Helper()
	router := gin.New()
	router.Use(AuthMiddleware(client))
	router.Any("/*path", func(c *gin.Context) { c.Status(http.StatusOK) })
	req := httptest.NewRequestWithContext(t.Context(), http.MethodGet, queryEventsPath, http.NoBody)
	req.Header.Set("Authorization", "Bearer "+token)
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, req)
	return recorder
}

func TestIssuedManagedKeyWorksAfterTheLegacySunset(t *testing.T) {
	core := newAPIKeyCore(t)
	client := NewAuthClient("synthetic-secret", core.server.URL)
	client.SetKeyAuthorityMode(keyAuthorityEnforce)
	client.SetLegacyKeySunset(time.Now().Add(-time.Hour))

	legacy, err := client.SignAPIKey(issuedTenant, "service", "developer")
	if err != nil {
		t.Fatal(err)
	}
	if got := bearerRequest(t, client, legacy).Code; got != http.StatusUnauthorized {
		t.Fatalf("legacy key after the sunset: %d, want 401", got)
	}

	recorder := managedKeyAdminRequest(t, client, tenantFound, operatorToken(t, client), `{"name":"service","reason":"legacy key sunset"}`)
	if recorder.Code != http.StatusCreated {
		t.Fatalf("issue: %d %s", recorder.Code, recorder.Body)
	}
	if recorder.Header().Get("Cache-Control") != "no-store" {
		t.Fatal("issued secret must not be cacheable")
	}
	var issued struct {
		TenantID string `json:"tenant_id"`
		KeyID    string `json:"key_id"`
		APIKey   string `json:"api_key"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &issued); err != nil || issued.TenantID != issuedTenant || issued.KeyID == "" || issued.APIKey == "" {
		t.Fatalf("issue response: %s", recorder.Body)
	}

	if len(core.ingested) != 1 {
		t.Fatalf("ingested %d events, want 1", len(core.ingested))
	}
	payload, payloadOK := core.ingested[0]["payload"].(map[string]any)
	key, keyOK := payload["key"].(map[string]any)
	if !payloadOK || !keyOK || core.ingested[0]["event_type"] != "apikey.created" || core.ingested[0]["entity_id"] != "apikey:"+issuedTenant ||
		key["id"] != issued.KeyID || key["created_by"] != "operator-1" || key["issue_reason"] != "legacy key sunset" {
		t.Fatalf("registration record: %v", core.ingested[0])
	}

	if got := bearerRequest(t, client, issued.APIKey); got.Code != http.StatusOK {
		t.Fatalf("issued key refused under enforce after the sunset: %d %s", got.Code, got.Body)
	}
	if got := bearerRequest(t, client, legacy).Code; got != http.StatusUnauthorized {
		t.Fatalf("issuing a new key revived the legacy key: %d", got)
	}

	keyPath := "/api/v1/admin/tenants/" + issuedTenant + "/api-keys/"
	operator := operatorToken(t, client)
	if got := managedKeyAdminCall(t, client, tenantFound, operator, http.MethodDelete, keyPath+issued.KeyID, ""); got.Code != http.StatusOK {
		t.Fatalf("revoke: %d %s", got.Code, got.Body)
	}
	revocation := core.ingested[len(core.ingested)-1]
	if revocation["event_type"] != "apikey.revoked" || revocation["entity_id"] != "apikey:"+issuedTenant {
		t.Fatalf("revocation record: %v", revocation)
	}
	if got := bearerRequest(t, client, issued.APIKey).Code; got != http.StatusUnauthorized {
		t.Fatalf("revoked key still served: %d", got)
	}
	if got := managedKeyAdminCall(t, client, tenantFound, operator, http.MethodDelete, keyPath+issued.KeyID, ""); got.Code != http.StatusOK ||
		!strings.Contains(got.Body.String(), "already_revoked") || len(core.ingested) != 2 {
		t.Fatalf("second revoke must be idempotent: %d %s, %d writes", got.Code, got.Body, len(core.ingested))
	}
	if got := managedKeyAdminCall(t, client, tenantFound, operator, http.MethodDelete, keyPath+"5f0c6a3e-8f43-4c55-9c2b-0b5b8b1b2b2b", "").Code; got != http.StatusNotFound {
		t.Fatalf("revoke unknown key: %d, want 404", got)
	}
	if got := managedKeyAdminCall(t, client, tenantFound, operator, http.MethodDelete, keyPath+issuedTenant, "").Code; got != http.StatusBadRequest {
		t.Fatalf("revoke by tenant id: %d, want 400", got)
	}
}

func TestManagedKeyIssuanceRefusals(t *testing.T) {
	core := newAPIKeyCore(t)
	client := NewAuthClient("synthetic-secret", core.server.URL)
	operator := operatorToken(t, client)
	valid := `{"name":"service","reason":"sunset"}`

	for name, body := range map[string]string{
		"no reason":     `{"name":"service"}`,
		"blank name":    `{"name":"  ","reason":"sunset"}`,
		"unknown field": `{"name":"service","reason":"sunset","role":"admin"}`,
		"not json":      `name=service`,
	} {
		if got := managedKeyAdminRequest(t, client, tenantFound, operator, body).Code; got != http.StatusBadRequest {
			t.Fatalf("%s: %d, want 400", name, got)
		}
	}
	missing := func(string) error { return domain.ErrTenantNotFound }
	if got := managedKeyAdminRequest(t, client, missing, operator, valid).Code; got != http.StatusNotFound {
		t.Fatalf("unknown tenant: %d, want 404", got)
	}
	broken := func(string) error { return errors.New("tenant store down") }
	if got := managedKeyAdminRequest(t, client, broken, operator, valid).Code; got != http.StatusServiceUnavailable {
		t.Fatalf("tenant lookup failure: %d, want 503", got)
	}

	managed, err := jwt.NewWithClaims(jwt.SigningMethodHS256, lifecycleClaims()).SignedString([]byte(client.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	legacy, err := client.SignAPIKey(issuedTenant, "service", "admin")
	if err != nil {
		t.Fatal(err)
	}
	for name, bearer := range map[string]string{"managed key": managed, "legacy key": legacy} {
		if got := managedKeyAdminRequest(t, client, tenantFound, bearer, valid).Code; got != http.StatusForbidden && got != http.StatusUnauthorized {
			t.Fatalf("%s issued a key: %d", name, got)
		}
	}
	if len(core.ingested) != 0 {
		t.Fatalf("a refused request reached Core: %v", core.ingested)
	}

	core.fail = true
	recorder := managedKeyAdminRequest(t, client, tenantFound, operator, valid)
	if recorder.Code != http.StatusServiceUnavailable || strings.Contains(recorder.Body.String(), "api_key") {
		t.Fatalf("unregistered key must not be returned: %d %s", recorder.Code, recorder.Body)
	}
}

func TestLegacySunsetRefusalLogsRefusedInShadowMode(t *testing.T) {
	gin.SetMode(gin.TestMode)
	tenant := "sunset-log-tenant"
	core, _ := keyAuthorityCore(t, http.StatusOK, emptyKeyPage(tenant))
	client := NewAuthClient("synthetic-secret", core.URL)
	client.SetKeyAuthorityMode(keyAuthorityShadow)
	client.SetLegacyKeySunset(time.Now().Add(-time.Hour))
	var logged bytes.Buffer
	log.SetOutput(&logged)
	defer log.SetOutput(os.Stderr)

	if got := lifecycleRequest(t, client, legacyOnboardingClaims(tenant), http.MethodGet, queryEventsPath, "").Code; got != http.StatusUnauthorized {
		t.Fatalf("legacy key after the sunset: %d, want 401", got)
	}
	if !strings.Contains(logged.String(), "API key authority refused: mode=shadow tenant="+tenant) || strings.Contains(logged.String(), "would refuse") {
		t.Fatalf("sunset refusal log: %q", logged.String())
	}
}

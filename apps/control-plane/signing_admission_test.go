package main

import (
	"crypto/ed25519"
	"encoding/base64"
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

	"github.com/allsource/control-plane/internal/domain/entities"
)

var (
	testCallerSeed = make([]byte, ed25519.SeedSize)
	testAdminKey   = ed25519.NewKeyFromSeed(append(make([]byte, 31), 2))
)

func init() {
	testCallerSeed[0] = 1
}

func testSigningGateway() *signingGateway {
	return newSigningGateway(
		base64.StdEncoding.EncodeToString(testCallerSeed),
		"owner-1="+base64.StdEncoding.EncodeToString(testAdminKey[ed25519.SeedSize:]),
	)
}

// signingCoreRecorder stands in for the tenant's home Core.
type signingCoreRecorder struct {
	mu       sync.Mutex
	requests []recordedSigningCall
	server   *httptest.Server
}

type recordedSigningCall struct {
	method, path, query string
	header              http.Header
	body                []byte
}

func newSigningCoreRecorder(t *testing.T) *signingCoreRecorder {
	t.Helper()
	rec := &signingCoreRecorder{}
	rec.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(r.Body)
		if err != nil {
			t.Error(err)
		}
		rec.mu.Lock()
		rec.requests = append(rec.requests, recordedSigningCall{r.Method, r.URL.Path, r.URL.RawQuery, r.Header.Clone(), body})
		rec.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		if _, err := w.Write([]byte(`{"ok":true}`)); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(rec.server.Close)
	return rec
}

func (r *signingCoreRecorder) calls() []recordedSigningCall {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]recordedSigningCall(nil), r.requests...)
}

type signingHarness struct {
	cp     *ControlPlane
	client *AuthClient
	core   *signingCoreRecorder
	key    clientKeyFixture
}

func newSigningHarness(t *testing.T, mode keyAuthorityMode) *signingHarness {
	t.Helper()
	gin.SetMode(gin.TestMode)
	key := newClientKeyFixture(t)
	page := clientKeyPage(clientKeyRegisteredEvent(key, 1))
	keys := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Client-key reads get the registration; a managed-key lookup for an
		// HS256 credential finds nothing registered.
		if strings.HasPrefix(r.URL.Query().Get("entity_id"), clientKeyEntityPrefix) {
			if err := json.NewEncoder(w).Encode(page); err != nil {
				t.Error(err)
			}
			return
		}
		if err := json.NewEncoder(w).Encode(lifecyclePage()); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(keys.Close)
	client := NewAuthClient("synthetic-secret", keys.URL)
	client.SetKeyAuthorityMode(mode)
	core := newSigningCoreRecorder(t)
	delegation, err := newDelegationClient(core.server.URL, "http://qs.test", "http://prime.test", client.SignDelegationJWT, nil)
	if err != nil {
		t.Fatal(err)
	}
	cp := &ControlPlane{router: gin.New(), authClient: client, delegation: delegation, signing: testSigningGateway()}
	cp.router.Use(cp.signingConfiguredMiddleware(), AuthMiddleware(client))
	cp.setupSigningRoutes()
	return &signingHarness{cp: cp, client: client, core: core, key: key}
}

func (h *signingHarness) do(t *testing.T, method, path, bearer, body string, headers map[string]string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequestWithContext(t.Context(), method, path, strings.NewReader(body))
	if bearer != "" {
		req.Header.Set("Authorization", "Bearer "+bearer)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	recorder := httptest.NewRecorder()
	h.cp.router.ServeHTTP(recorder, req)
	return recorder
}

func (h *signingHarness) assertion(t *testing.T) string {
	t.Helper()
	return signAssertion(t, h.key, func(claims jwt.MapClaims, _ map[string]any) {
		claims["jti"] = "jti-" + time.Now().Format(time.RFC3339Nano) + "-" + t.Name()
	})
}

func (h *signingHarness) hs256(t *testing.T, claims *Claims) string {
	t.Helper()
	token, err := jwt.NewWithClaims(jwt.SigningMethodHS256, claims).SignedString([]byte(h.client.jwtSecret))
	if err != nil {
		t.Fatal(err)
	}
	return token
}

func standardClaims(ttl time.Duration) jwt.StandardClaims {
	now := time.Now()
	return jwt.StandardClaims{Issuer: "allsource", IssuedAt: now.Unix(), ExpiresAt: now.Add(ttl).Unix()}
}

func TestSigningAdmissionAcceptsOnlyAVerifiedClientAssertion(t *testing.T) {
	for _, mode := range []keyAuthorityMode{keyAuthorityOff, keyAuthorityShadow, keyAuthorityEnforce} {
		t.Run(string(mode), func(t *testing.T) {
			h := newSigningHarness(t, mode)
			dashboard := h.hs256(t, &Claims{UserID: "user-1", TenantID: assertedTenant, Role: entities.RoleAdmin, Email: "owner@example.com", StandardClaims: standardClaims(time.Hour)})
			operator := h.hs256(t, &Claims{UserID: "operator", Username: "operator", TenantID: assertedTenant, Role: entities.RoleAdmin, StandardClaims: standardClaims(time.Hour)})
			service := h.hs256(t, &Claims{UserID: "svc", Name: "svc", TenantID: assertedTenant, Role: entities.RoleServiceAccount, IsAPIKey: true, StandardClaims: standardClaims(24 * time.Hour)})
			forged := h.hs256(t, &Claims{UserID: assertedClient + ":" + h.key.kid, TenantID: assertedTenant, Role: entities.RoleServiceAccount, IsAPIKey: true, CredentialKind: clientAssertionKind, StandardClaims: standardClaims(time.Minute)})
			delegation, err := h.client.SignDelegationJWT("someone", assertedTenant, entities.RoleAdmin)
			if err != nil {
				t.Fatal(err)
			}
			for name, token := range map[string]string{
				"dashboard session": dashboard, "operator jwt": operator, "service jwt": service,
				"hs256 claiming client_assertion": forged, "delegation": delegation,
				"no credential": "",
			} {
				for _, path := range []string{"/api/v1/signing/requests", "/api/v1/signing/requests/r1/approve"} {
					got := h.do(t, http.MethodPost, path, token, `{"payload_digest":"x"}`, nil)
					if got.Code != http.StatusForbidden || errorCode(t, got) != "signing_credential_refused" {
						t.Fatalf("%s on %s: want 403 signing_credential_refused, got %d %s", name, path, got.Code, got.Body)
					}
				}
			}
			if n := len(h.core.calls()); n != 0 {
				t.Fatalf("%d refused calls reached Core", n)
			}

			got := h.do(t, http.MethodPost, "/api/v1/signing/requests", h.assertion(t), `{}`, nil)
			if got.Code != http.StatusOK {
				t.Fatalf("client assertion refused: %d %s", got.Code, got.Body)
			}
			calls := h.core.calls()
			if len(calls) != 1 || calls[0].header.Get(signingCallerHeader) == "" {
				t.Fatalf("admitted call did not reach Core with a caller token: %+v", calls)
			}
		})
	}
}

func TestSigningAdmissionRefusesAskKeys(t *testing.T) {
	me := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		if _, err := w.Write([]byte(`{"id":"key-1","username":"k","role":"admin","tenant_id":"` + assertedTenant + `"}`)); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(me.Close)
	h := newSigningHarness(t, keyAuthorityEnforce)
	h.client.coreURL = me.URL
	got := h.do(t, http.MethodPost, "/api/v1/signing/requests", "ask_live_key", `{}`, nil)
	if got.Code != http.StatusForbidden || errorCode(t, got) != "signing_credential_refused" {
		t.Fatalf("ask_ key: %d %s", got.Code, got.Body)
	}
}

func TestSigningAdmissionThumbprintComesFromTheVerifiedJWK(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	got := h.do(t, http.MethodGet, "/api/v1/signing/keys", h.assertion(t), "", nil)
	if got.Code != http.StatusOK {
		t.Fatalf("read refused: %d %s", got.Code, got.Body)
	}
	claims := decodeCallerToken(t, h.core.calls()[0].header.Get(signingCallerHeader))
	if claims.Thumbprint != h.key.jwk.thumbprint() || claims.ClientID != assertedClient {
		t.Fatalf("principal not from the registration: %+v", claims)
	}
}

func TestSigningScopeIsOutsideEveryKeyScope(t *testing.T) {
	c, _ := gin.CreateTestContext(httptest.NewRecorder())
	for _, path := range []string{"/api/v1/signing/requests", "/api/v1/signing/requests/r/approve", "/api/v1/signing/keys/a"} {
		c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodPost, path, http.NoBody)
		if got := managedScope(c); got != signingRouteScope {
			t.Fatalf("%s scope %q", path, got)
		}
		if managedKeyAllows(c, &managedKeyRecord{Scopes: []string{managedScopeRead, managedScopeWrite, managedSchemaWrite}}, entities.RoleAdmin) {
			t.Fatalf("a managed key reached %s", path)
		}
		if !assertedKeyAllows(c, &clientKeyRecord{Scopes: []string{managedScopeRead}, Role: entities.RoleReadOnly}) {
			t.Fatalf("a client assertion was refused %s by its ADR-022 scopes", path)
		}
	}
	c.Request = httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/api/v1/signing/admin/keys", http.NoBody)
	if managedScope(c) == signingRouteScope {
		t.Fatal("admin routes must not take the request-route scope")
	}
	if validKeyScopes([]string{signingRouteScope}) {
		t.Fatal("a managed key may not be issued the signing scope")
	}
}

func TestSigningRoutesAreNotBillableEgress(t *testing.T) {
	for _, path := range []string{"/api/v1/signing/requests", "/api/v1/signing/admin/grants", "/api/v1/signing/keys"} {
		if billableEgressPath(path) {
			t.Fatalf("%s counted as billable egress", path)
		}
	}
}

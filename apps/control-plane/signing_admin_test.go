package main

import (
	"bytes"
	"crypto/ed25519"
	"fmt"
	"log"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/dgrijalva/jwt-go"
	"github.com/gin-gonic/gin"

	"github.com/allsource/control-plane/internal/domain/entities"
)

func mintSigningAdminToken(t *testing.T, key ed25519.PrivateKey, kid string, edit func(*signingAdminClaims)) string {
	t.Helper()
	now := time.Now().Unix()
	claims := signingAdminClaims{Sub: "decebal", Aud: signingAdminAudience, TenantID: assertedTenant, Method: http.MethodPost,
		Path: "/api/v1/signing/admin/grants", BodySHA256: sha256Hex([]byte(signingAdminGrantBody)), JTI: "admin-jti-" + t.Name(),
		IssuedAt: now, ExpiresAt: now + 120}
	if edit != nil {
		edit(&claims)
	}
	token, err := encodeJWS(key, map[string]string{"alg": "EdDSA", "kid": kid}, claims)
	if err != nil {
		t.Fatal(err)
	}
	return token
}

const signingAdminGrantBody = `{"client_id":"approver-client","thumbprint":"thumb","role":"approve"}`

func TestSigningAdminForwardsOnlyAVerifiedAdminToken(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	token := mintSigningAdminToken(t, testAdminKey, "owner-1", nil)
	got := h.do(t, http.MethodPost, "/api/v1/signing/admin/grants", "", signingAdminGrantBody, map[string]string{signingAdminHeader: token})
	if got.Code != http.StatusOK {
		t.Fatalf("valid admin token refused: %d %s", got.Code, got.Body)
	}
	calls := h.core.calls()
	if len(calls) != 1 || calls[0].path != "/api/v1/signing/admin/grants" || string(calls[0].body) != signingAdminGrantBody {
		t.Fatalf("not forwarded verbatim: %+v", calls)
	}
	if calls[0].header.Get(signingAdminHeader) != token {
		t.Fatal("admin token not forwarded unchanged")
	}
	bearer := strings.TrimPrefix(calls[0].header.Get("Authorization"), "Bearer ")
	claims, err := h.client.ValidateToken(bearer)
	if err != nil {
		t.Fatal(err)
	}
	if claims.UserID != "signing-admin:decebal" || claims.TenantID != assertedTenant || claims.Role != entities.RoleAdmin {
		t.Fatalf("delegation: %+v", claims)
	}
}

func TestSigningAdminRefusals(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	other := ed25519.NewKeyFromSeed(make([]byte, ed25519.SeedSize))
	dashboard := h.hs256(t, &Claims{UserID: "owner", TenantID: assertedTenant, Role: entities.RoleAdmin, Email: "o@example.com",
		StandardClaims: jwt.StandardClaims{Issuer: "allsource", IssuedAt: time.Now().Unix(), ExpiresAt: time.Now().Add(time.Hour).Unix()}})
	cases := map[string]struct {
		token, bearer, body, path string
	}{
		"no token, dashboard bearer": {bearer: dashboard},
		"no token, client assertion": {bearer: h.assertion(t)},
		"unknown kid":                {token: mintSigningAdminToken(t, testAdminKey, "owner-9", nil)},
		"wrong signer":               {token: mintSigningAdminToken(t, other, "owner-1", nil)},
		"wrong audience":             {token: mintSigningAdminToken(t, testAdminKey, "owner-1", func(c *signingAdminClaims) { c.Aud = signingCallerAudience })},
		"expired": {token: mintSigningAdminToken(t, testAdminKey, "owner-1", func(c *signingAdminClaims) {
			c.IssuedAt -= 600
			c.ExpiresAt -= 600
		})},
		"lifetime over 300": {token: mintSigningAdminToken(t, testAdminKey, "owner-1", func(c *signingAdminClaims) { c.ExpiresAt = c.IssuedAt + 301 })},
		"wrong method":      {token: mintSigningAdminToken(t, testAdminKey, "owner-1", func(c *signingAdminClaims) { c.Method = http.MethodGet })},
		"wrong path":        {token: mintSigningAdminToken(t, testAdminKey, "owner-1", nil), path: "/api/v1/signing/admin/grants/revoke"},
		"wrong body":        {token: mintSigningAdminToken(t, testAdminKey, "owner-1", nil), body: `{"role":"request"}`},
	}
	for name, tc := range cases {
		path, body := tc.path, tc.body
		if path == "" {
			path = "/api/v1/signing/admin/grants"
		}
		if body == "" {
			body = signingAdminGrantBody
		}
		headers := map[string]string{}
		if tc.token != "" {
			headers[signingAdminHeader] = tc.token
		}
		got := h.do(t, http.MethodPost, path, tc.bearer, body, headers)
		if got.Code != http.StatusForbidden || errorCode(t, got) != "signing_admin_required" {
			t.Fatalf("%s: %d %s", name, got.Code, got.Body)
		}
	}
	if n := len(h.core.calls()); n != 0 {
		t.Fatalf("%d refused admin calls reached Core", n)
	}
}

func TestSigningAdminSkipsTheBearerMiddleware(t *testing.T) {
	if !isSigningAdminRoute("/api/v1/signing/admin/keys/import") || isSigningAdminRoute("/api/v1/signing/requests") {
		t.Fatal("admin route classification")
	}
	h := newSigningHarness(t, keyAuthorityEnforce)
	got := h.do(t, http.MethodGet, "/api/v1/signing/admin/grants", "", "", nil)
	if got.Code == http.StatusUnauthorized {
		t.Fatal("bearer middleware answered an admin route")
	}
}

func TestSigningAdminRefusalHidesTheReason(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	unknownKid := h.do(t, http.MethodPost, "/api/v1/signing/admin/grants", "", signingAdminGrantBody,
		map[string]string{signingAdminHeader: mintSigningAdminToken(t, testAdminKey, "owner-9", nil)})
	badSignature := h.do(t, http.MethodPost, "/api/v1/signing/admin/grants", "", signingAdminGrantBody,
		map[string]string{signingAdminHeader: mintSigningAdminToken(t, ed25519.NewKeyFromSeed(make([]byte, ed25519.SeedSize)), "owner-1", nil)})
	if unknownKid.Body.String() != badSignature.Body.String() {
		t.Fatalf("refusals differ by reason: %s vs %s", unknownKid.Body, badSignature.Body)
	}
}

func TestSigningAdminRefusesAQueryString(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	token := mintSigningAdminToken(t, testAdminKey, "owner-1", nil)
	got := h.do(t, http.MethodPost, "/api/v1/signing/admin/grants?role=approve", "", signingAdminGrantBody,
		map[string]string{signingAdminHeader: token})
	if got.Code != http.StatusForbidden || errorCode(t, got) != "signing_admin_required" {
		t.Fatalf("query string admitted: %d %s", got.Code, got.Body)
	}
	if n := len(h.core.calls()); n != 0 {
		t.Fatalf("%d calls with a query reached Core", n)
	}
}

func TestSigningAdminBodyLimits(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	cases := map[string]int{
		"/api/v1/signing/admin/keys/release/disable": signingLimitSmall,
		"/api/v1/signing/admin/keys/release/enable":  signingLimitSmall,
		"/api/v1/signing/admin/keys":                 signingLimitLabel,
		"/api/v1/signing/admin/keys/import":          signingLimitLabel,
		"/api/v1/signing/admin/grants":               signingLimitLabel,
		"/api/v1/signing/admin/grants/revoke":        signingLimitLabel,
	}
	for path, limit := range cases {
		for _, size := range []int{limit, limit + 1} {
			body := strings.Repeat("a", size)
			token := mintSigningAdminToken(t, testAdminKey, "owner-1", func(c *signingAdminClaims) {
				c.Path = path
				c.BodySHA256 = sha256Hex([]byte(body))
				c.JTI = fmt.Sprintf("%s-%d", path, size)
			})
			got := h.do(t, http.MethodPost, path, "", body, map[string]string{signingAdminHeader: token})
			tooLarge := got.Code == http.StatusRequestEntityTooLarge
			if tooLarge != (size > limit) {
				t.Fatalf("%s with %d bytes (limit %d): %d %s", path, size, limit, got.Code, got.Body)
			}
		}
	}
}

func TestRecoveryNeverLogsSigningHeaders(t *testing.T) {
	gin.SetMode(gin.DebugMode)
	t.Cleanup(func() { gin.SetMode(gin.TestMode) })
	var logged bytes.Buffer
	log.SetOutput(&logged)
	t.Cleanup(func() { log.SetOutput(os.Stderr) })
	router := gin.New()
	router.Use(recoveryWithoutHeaders())
	router.POST("/panic", func(*gin.Context) { panic("boom") })
	req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/panic", nil)
	req.Header.Set(signingAdminHeader, "admin-token-secret")
	req.Header.Set(signingCallerHeader, "caller-token-secret")
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, req)
	if recorder.Code != http.StatusInternalServerError || !strings.Contains(logged.String(), "boom") {
		t.Fatalf("panic not recovered and logged: %d %q", recorder.Code, logged.String())
	}
	if strings.Contains(logged.String(), "token-secret") {
		t.Fatalf("a signing header reached the log: %q", logged.String())
	}
}

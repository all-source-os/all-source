package main

import (
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"
)

func decodeCallerToken(t *testing.T, token string) signingCallerClaims {
	t.Helper()
	parts := strings.Split(token, ".")
	if len(parts) != 3 {
		t.Fatalf("caller token is not a compact JWS: %q", token)
	}
	signature, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		t.Fatal(err)
	}
	public := ed25519.PublicKey(ed25519.NewKeyFromSeed(testCallerSeed)[ed25519.SeedSize:])
	if !ed25519.Verify(public, []byte(parts[0]+"."+parts[1]), signature) {
		t.Fatal("caller token does not verify with the gateway's public key")
	}
	raw, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		t.Fatal(err)
	}
	var claims signingCallerClaims
	if err := json.Unmarshal(raw, &claims); err != nil {
		t.Fatal(err)
	}
	return claims
}

func TestSigningCallerTokenClaimsPerRoute(t *testing.T) {
	digest := strings.Repeat("ab", 32)
	cases := []struct {
		method, path, body, route string
		requestID, payloadDigest  string
	}{
		{http.MethodPost, "/api/v1/signing/requests", `{"key_alias":"k"}`, "POST /api/v1/signing/requests", "", ""},
		{http.MethodGet, "/api/v1/signing/requests?state=pending", "", "GET /api/v1/signing/requests", "", ""},
		{http.MethodGet, "/api/v1/signing/requests/req-1", "", "GET /api/v1/signing/requests/{id}", "", ""},
		{http.MethodPost, "/api/v1/signing/requests/req-1/approve", `{"payload_digest":"` + digest + `","payload":"eA=="}`, "POST /api/v1/signing/requests/{id}/approve", "req-1", digest},
		{http.MethodPost, "/api/v1/signing/requests/req-1/reject", `{"payload_digest":"` + digest + `","reason":"no"}`, "POST /api/v1/signing/requests/{id}/reject", "req-1", digest},
		{http.MethodPost, "/api/v1/signing/requests/req-1/cancel", ``, "POST /api/v1/signing/requests/{id}/cancel", "req-1", ""},
		{http.MethodGet, "/api/v1/signing/keys", "", "GET /api/v1/signing/keys", "", ""},
		{http.MethodGet, "/api/v1/signing/keys/longhand-skills", "", "GET /api/v1/signing/keys/{alias}", "", ""},
	}
	for _, tc := range cases {
		t.Run(tc.route, func(t *testing.T) {
			h := newSigningHarness(t, keyAuthorityEnforce)
			got := h.do(t, tc.method, tc.path, h.assertion(t), tc.body, nil)
			if got.Code != http.StatusOK {
				t.Fatalf("%d %s", got.Code, got.Body)
			}
			call := h.core.calls()[0]
			if call.path != strings.Split(tc.path, "?")[0] {
				t.Fatalf("forwarded to %s", call.path)
			}
			claims := decodeCallerToken(t, call.header.Get(signingCallerHeader))
			if claims.Aud != signingCallerAudience || claims.TenantID != assertedTenant || claims.Route != tc.route ||
				claims.ClientID != assertedClient || claims.AssertionJTI == "" || claims.RequestID != tc.requestID ||
				claims.PayloadDigest != tc.payloadDigest || claims.ExpiresAt-claims.IssuedAt != 60 {
				t.Fatalf("claims: %+v", claims)
			}
			if claims.BodySHA256 != sha256Hex(call.body) || string(call.body) != tc.body {
				t.Fatalf("body digest %s does not cover the forwarded body %q", claims.BodySHA256, call.body)
			}
			if !strings.HasPrefix(call.header.Get("Authorization"), "Bearer ") {
				t.Fatal("no delegation bearer to Core")
			}
		})
	}
}

// The caller token vector Core's verifier test reads: fixed seed, fixed
// claims, deterministic Ed25519.
func TestSigningCallerTokenSharedVector(t *testing.T) {
	path := "../../sdks/contract/signing/caller_token_vector.json"
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var vector struct {
		SeedBase64 string              `json:"seed_base64"`
		PublicKey  string              `json:"public_key_base64"`
		Claims     signingCallerClaims `json:"claims"`
		Body       string              `json:"body"`
		Token      string              `json:"token"`
	}
	if err := json.Unmarshal(raw, &vector); err != nil {
		t.Fatal(err)
	}
	key := parseEd25519Seed(vector.SeedBase64)
	if base64.StdEncoding.EncodeToString(key[ed25519.SeedSize:]) != vector.PublicKey {
		t.Fatal("vector public key does not match its seed")
	}
	if vector.Claims.BodySHA256 != sha256Hex([]byte(vector.Body)) {
		t.Fatal("vector body digest does not match its body")
	}
	token, err := mintCallerToken(key, vector.Claims)
	if err != nil {
		t.Fatal(err)
	}
	if token != vector.Token {
		t.Fatalf("minted token differs from the shared vector:\n got %s\nwant %s", token, vector.Token)
	}
}

func TestSigningUnconfiguredIsCheckedFirst(t *testing.T) {
	for name, gateway := range map[string]*signingGateway{
		"no caller key": newSigningGateway("", "owner-1="+base64.StdEncoding.EncodeToString(testAdminKey[ed25519.SeedSize:])),
		"no admin keys": newSigningGateway(base64.StdEncoding.EncodeToString(testCallerSeed), ""),
		"malformed":     newSigningGateway("short", "owner-1=xyz"),
	} {
		t.Run(name, func(t *testing.T) {
			h := newSigningHarness(t, keyAuthorityEnforce)
			h.cp.signing = gateway
			for _, path := range []string{"/api/v1/signing/requests", "/api/v1/signing/keys", "/api/v1/signing/admin/keys"} {
				for _, bearer := range []string{h.assertion(t), ""} {
					got := h.do(t, http.MethodPost, path, bearer, `{}`, nil)
					if got.Code != http.StatusServiceUnavailable || errorCode(t, got) != "signing_unconfigured" {
						t.Fatalf("%s (credential %t): %d %s", path, bearer != "", got.Code, got.Body)
					}
				}
			}
		})
	}
}

func TestSigningHomeRouting(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	d := h.cp.delegation
	if u, err := d.signingHomeCore(assertedTenant); err != nil || u != d.core {
		t.Fatalf("no regional map must route to the default Core: %v %v", u, err)
	}
	if err := d.addRegionalCore("lhr", "http://core.lhr.test"); err != nil {
		t.Fatal(err)
	}
	d.setHomeRegionResolver(func(tenant string) (string, error) {
		switch tenant {
		case "lhr-tenant":
			return "lhr", nil
		case "default-tenant":
			return "iad", nil
		case "fra-tenant":
			return "fra", nil
		}
		return "", errors.New("lookup failed")
	})
	if u, err := d.signingHomeCore("lhr-tenant"); err != nil || u.Host != "core.lhr.test" {
		t.Fatalf("lhr tenant: %v %v", u, err)
	}
	if u, err := d.signingHomeCore("default-tenant"); err != nil || u != d.core {
		t.Fatalf("default-region tenant must go to the default Core: %v %v", u, err)
	}
	if _, err := d.signingHomeCore("unknown"); err == nil {
		t.Fatal("a failed lookup fell back to the default Core")
	}
	if _, err := d.signingHomeCore("fra-tenant"); !errors.Is(err, errHomeCoreUnknown) {
		t.Fatal("a region with no regional Core fell back to the default Core")
	}
	if _, err := d.signingHomeCore(""); err == nil {
		t.Fatal("an empty tenant resolved")
	}
	if d.coreForTenant("unknown") != d.core {
		t.Fatal("other routes keep falling back to the default Core")
	}

	got := h.do(t, http.MethodGet, "/api/v1/signing/keys", h.assertion(t), "", nil)
	if got.Code != http.StatusServiceUnavailable || errorCode(t, got) != "home_core_unknown" {
		t.Fatalf("lookup failure: %d %s", got.Code, got.Body)
	}
}

func TestSigningWriteRateLimit(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	now := time.Unix(1_800_000_000, 0)
	h.cp.signing.now = func() time.Time { return now }
	for i := 0; i < signingWritesPerMinute; i++ {
		if got := h.do(t, http.MethodPost, "/api/v1/signing/requests", h.assertion(t), `{}`, nil); got.Code != http.StatusOK {
			t.Fatalf("write %d refused: %d %s", i+1, got.Code, got.Body)
		}
	}
	got := h.do(t, http.MethodPost, "/api/v1/signing/requests/r/cancel", h.assertion(t), ``, nil)
	if got.Code != http.StatusTooManyRequests || errorCode(t, got) != "signing_rate_limited" || got.Header().Get("Retry-After") == "" {
		t.Fatalf("61st write: %d %s %v", got.Code, got.Body, got.Header())
	}
	if got := h.do(t, http.MethodGet, "/api/v1/signing/requests", h.assertion(t), "", nil); got.Code != http.StatusOK {
		t.Fatalf("reads are unlimited: %d", got.Code)
	}
	now = now.Add(61 * time.Second)
	if got := h.do(t, http.MethodPost, "/api/v1/signing/requests", h.assertion(t), `{}`, nil); got.Code != http.StatusOK {
		t.Fatalf("write after the window: %d", got.Code)
	}
}

func TestSigningBodyLimits(t *testing.T) {
	h := newSigningHarness(t, keyAuthorityEnforce)
	cases := map[string]int{
		"/api/v1/signing/requests":           signingLimitRequest,
		"/api/v1/signing/requests/r/approve": signingLimitApprove,
		"/api/v1/signing/requests/r/reject":  signingLimitRequest,
		"/api/v1/signing/requests/r/cancel":  signingLimitSmall,
	}
	for path, limit := range cases {
		over := strings.Repeat("a", limit+1)
		got := h.do(t, http.MethodPost, path, h.assertion(t), over, nil)
		if got.Code != http.StatusRequestEntityTooLarge || errorCode(t, got) != "payload_too_large" {
			t.Fatalf("%s at %d bytes: %d %s", path, limit+1, got.Code, got.Body)
		}
		at := strings.Repeat("a", limit)
		if got := h.do(t, http.MethodPost, path, h.assertion(t), at, nil); got.Code != http.StatusOK {
			t.Fatalf("%s refused a body of exactly %d bytes: %d %s", path, limit, got.Code, got.Body)
		}
	}
}

func TestSigningRateLimitIsPerClient(t *testing.T) {
	limiter := newSigningRateLimiter(signingWritesPerMinute, time.Minute)
	now := time.Unix(1_800_000_000, 0)
	requester := signingLimitKey("tenant-a", "longhand-request")
	for i := 0; i < signingWritesPerMinute; i++ {
		if _, ok := limiter.allow(requester, now); !ok {
			t.Fatalf("write %d refused", i+1)
		}
	}
	if _, ok := limiter.allow(requester, now); ok {
		t.Fatal("requester over its limit was allowed")
	}
	if _, ok := limiter.allow(signingLimitKey("tenant-a", "longhand-approve"), now); !ok {
		t.Fatal("the approver was throttled by the requester's writes")
	}
	if _, ok := limiter.allow(signingLimitKey("tenant-b", "longhand-request"), now); !ok {
		t.Fatal("another tenant's client was throttled")
	}
}

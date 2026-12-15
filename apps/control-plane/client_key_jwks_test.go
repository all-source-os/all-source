package main

import (
	"context"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func TestPublicAddressAllowList(t *testing.T) {
	for raw, want := range map[string]bool{
		"8.8.8.8": true, "2606:4700:4700::1111": true,
		"127.0.0.1": false, "10.1.2.3": false, "172.16.0.1": false, "192.168.1.1": false, "169.254.169.254": false,
		"100.64.0.1": false, "0.1.2.3": false, "192.0.0.8": false, "198.18.0.1": false, "240.0.0.1": false,
		"255.255.255.255": false, "224.0.0.1": false, "::1": false, "::": false, "fe80::1": false, "fc00::1": false,
		"fdaa::1": false, "64:ff9b::a00:1": false, "2002:a00:1::": false, "2001:db8::1": false, "100::1": false,
		"::ffff:10.0.0.1": false, "::ffff:8.8.8.8": true, "::a00:1": false,
	} {
		if got := publicAddress(netip.MustParseAddr(raw)); got != want {
			t.Fatalf("publicAddress(%s) = %v, want %v", raw, got, want)
		}
	}
}

func TestJWKSURIValidation(t *testing.T) {
	for raw, ok := range map[string]bool{
		"https://example.com/.well-known/jwks.json":        true,
		"https://example.com:8443/jwks":                    true,
		"http://example.com/jwks":                          false,
		"https://10.0.0.1/jwks":                            false,
		"https://[::1]/jwks":                               false,
		"https://user:pass@example.com/jwks":               false,
		"https://example.com/jwks#frag":                    false,
		"https:///jwks":                                    false,
		"https://example.com/" + strings.Repeat("a", 2048): false,
	} {
		if (validJWKSURI(raw) == nil) != ok {
			t.Fatalf("validJWKSURI(%q) ok=%v", raw, !ok)
		}
	}
}

func jwksKey(f clientKeyFixture, extra map[string]any) map[string]any {
	key := map[string]any{"kty": "EC", "crv": "P-256", "x": f.jwk.X, "y": f.jwk.Y}
	for name, value := range extra {
		key[name] = value
	}
	return key
}

func jwksDocument(t *testing.T, keys ...map[string]any) []byte {
	t.Helper()
	body, err := json.Marshal(map[string]any{"keys": keys})
	if err != nil {
		t.Fatal(err)
	}
	return body
}

func TestJWKSAdmission(t *testing.T) {
	a, b := newClientKeyFixture(t), newClientKeyFixture(t)
	admitted, skipped, outcome := admitJWKS(jwksDocument(t,
		jwksKey(a, map[string]any{"kid": "publisher-opaque-kid", "use": "sig", "alg": "ES256"}),
		jwksKey(b, map[string]any{"use": "enc"}),
		jwksKey(b, map[string]any{"alg": "RS256"}),
		map[string]any{"kty": "RSA", "n": "AQAB", "e": "AQAB"},
	))
	if outcome != "" || len(admitted) != 1 || admitted[a.kid].X != a.jwk.X || len(skipped) != 3 {
		t.Fatalf("admission: %q %v %v", outcome, admitted, skipped)
	}
	if _, _, outcome := admitJWKS(jwksDocument(t, jwksKey(a, nil), jwksKey(b, map[string]any{"d": b.privateJWK().D}))); outcome != "private_key_published" {
		t.Fatalf("a published private key must fail the whole document: %q", outcome)
	}
	many := make([]map[string]any, jwksMaxKeys+1)
	for i := range many {
		many[i] = jwksKey(a, nil)
	}
	if _, _, outcome := admitJWKS(jwksDocument(t, many...)); outcome != "invalid_document" {
		t.Fatalf("more than 20 keys: %q", outcome)
	}
	if _, _, outcome := admitJWKS([]byte(`{"nokeys":[]}`)); outcome != "invalid_document" {
		t.Fatalf("no keys array: %q", outcome)
	}
}

func TestJWKSSkipRequiresACompleteLastSync(t *testing.T) {
	source := &clientKeySource{UpdatedAt: "2026-12-11T00:00:00Z"}
	ok := &jwksSyncResult{At: "2026-12-11T01:00:00Z", Outcome: "ok", Kids: []string{"a"}}
	if !skipAllowed(source, ok, false, []string{"a"}) || !skipAllowed(source, ok, true, nil) {
		t.Fatal("an unchanged document after a complete sync must skip")
	}
	for name, last := range map[string]*jwksSyncResult{
		"no last sync":   nil,
		"failed write":   {At: ok.At, Outcome: "authority_unavailable", Kids: []string{"a"}},
		"deferred kids":  {At: ok.At, Outcome: "deferred", Kids: []string{"a"}, Deferred: []string{"b"}},
		"source changed": {At: "2026-12-10T00:00:00Z", Outcome: "ok", Kids: []string{"a"}},
	} {
		if skipAllowed(source, last, true, []string{"a"}) {
			t.Fatalf("%s: skipped", name)
		}
	}
	if skipAllowed(source, ok, false, []string{"a", "b"}) {
		t.Fatal("a changed kid set must not skip")
	}
}

// jwksServer serves a mutable document over TLS as example.com.
type jwksServer struct {
	mu     sync.Mutex
	body   []byte
	status int
	// onFetch runs on each request, before the answer.
	onFetch func()
	hits    atomic.Int64
	server  *httptest.Server
}

func newJWKSServer(t *testing.T) *jwksServer {
	t.Helper()
	s := &jwksServer{status: http.StatusOK}
	s.server = httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		s.hits.Add(1)
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.onFetch != nil {
			s.onFetch()
		}
		w.WriteHeader(s.status)
		if s.status == http.StatusOK {
			_, _ = w.Write(s.body) //nolint:errcheck // test response
		}
	}))
	t.Cleanup(s.server.Close)
	return s
}

func (s *jwksServer) serve(status int, body []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.status, s.body = status, body
}

// uri names example.com, the name in httptest's certificate, on the server's port.
func (s *jwksServer) uri(t *testing.T) string {
	t.Helper()
	u, err := url.Parse(s.server.URL)
	if err != nil {
		t.Fatal(err)
	}
	return "https://example.com:" + u.Port() + "/jwks.json"
}

func (s *jwksServer) fetcher(allow func(netip.Addr) bool) *jwksFetcher {
	roots := x509.NewCertPool()
	roots.AddCert(s.server.Certificate())
	return &jwksFetcher{
		resolve: func(context.Context, string) ([]netip.Addr, error) {
			return []netip.Addr{netip.MustParseAddr("127.0.0.1")}, nil
		},
		allow: allow,
		roots: roots,
	}
}

func syncResult(t *testing.T, recorder *httptest.ResponseRecorder) *jwksSyncResult {
	t.Helper()
	var body struct {
		Status *jwksSyncStatus `json:"status"`
	}
	if recorder.Code != http.StatusOK || json.Unmarshal(recorder.Body.Bytes(), &body) != nil || body.Status == nil || body.Status.Last == nil || body.Status.NextDueAt == "" {
		t.Fatalf("sync: %d %s", recorder.Code, recorder.Body)
	}
	return body.Status.Last
}

func TestJWKSSourceAgainstCore(t *testing.T) {
	s := newSelfServeStack(t)
	s.cp.registerClientKeySourceRoutes(s.router.Group("/api/v1/tenants"))
	owner := s.session(t, selfServeOwner, selfServeTenant, nil)
	server := newJWKSServer(t)
	s.cp.jwks = server.fetcher(func(netip.Addr) bool { return true })
	sourcePath := "/api/v1/tenants/" + selfServeTenant + "/client-key-source"
	put := func(revokeMissing bool) {
		body := fmt.Sprintf(`{"jwks_uri":%q,"client_id":%q,"scopes":["events:read"],"revoke_missing":%v}`, server.uri(t), assertedClient, revokeMissing)
		if recorder := s.do(t, owner, http.MethodPut, sourcePath, body, nil); recorder.Code != http.StatusOK {
			t.Fatalf("put source: %d %s", recorder.Code, recorder.Body)
		}
	}
	syncNow := func() *jwksSyncResult {
		s.cp.jwksManual = manualSyncLimiter{}
		return syncResult(t, s.do(t, owner, http.MethodPost, sourcePath+"/sync", "", nil))
	}

	for name, body := range map[string]string{
		"http":       `{"jwks_uri":"http://example.com/jwks","client_id":"c","scopes":["events:read"],"revoke_missing":false}`,
		"ip literal": `{"jwks_uri":"https://10.0.0.1/jwks","client_id":"c","scopes":["events:read"],"revoke_missing":false}`,
	} {
		if recorder := s.do(t, owner, http.MethodPut, sourcePath, body, nil); recorder.Code != http.StatusBadRequest || errorCode(t, recorder) != "invalid_source" {
			t.Fatalf("%s: %d %s", name, recorder.Code, recorder.Body)
		}
	}
	if recorder := s.do(t, s.session(t, selfServeMember, selfServeTenant, nil), http.MethodPut, sourcePath, `{}`, nil); recorder.Code != http.StatusForbidden {
		t.Fatalf("a member set a source: %d", recorder.Code)
	}

	a, b := newClientKeyFixture(t), newClientKeyFixture(t)
	put(false)
	server.serve(http.StatusOK, jwksDocument(t, jwksKey(a, map[string]any{"kid": "opaque"})))
	if result := syncNow(); result.Outcome != "ok" || len(result.Registered) != 1 || result.Registered[0] != a.kid {
		t.Fatalf("first sync: %+v", result)
	}
	if recorder := s.do(t, tenantAssertion(t, a), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("a JWKS key authenticates: %d %s", recorder.Code, recorder.Body)
	}
	hits := server.hits.Load()
	unchanged := syncNow()
	if unchanged.Outcome != "ok" || len(unchanged.Registered) != 0 || server.hits.Load() != hits+1 {
		t.Fatalf("an unchanged document: %+v", unchanged)
	}
	if recorder := s.do(t, owner, http.MethodGet, sourcePath, "", nil); !strings.Contains(recorder.Body.String(), unchanged.At) {
		t.Fatalf("the stored status must show the latest sync time %s: %s", unchanged.At, recorder.Body)
	}
	if recorder := s.do(t, owner, http.MethodPost, sourcePath+"/sync", "", nil); recorder.Code != http.StatusTooManyRequests {
		t.Fatalf("on-demand sync spacing: %d", recorder.Code)
	}

	server.serve(http.StatusInternalServerError, nil)
	if result := syncNow(); result.Outcome != "fetch_failed" {
		t.Fatalf("source down: %+v", result)
	}
	if recorder := s.do(t, tenantAssertion(t, a), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("a source outage refused a registered key: %d", recorder.Code)
	}

	server.serve(http.StatusOK, jwksDocument(t, jwksKey(b, nil)))
	if result := syncNow(); result.Outcome != "ok" || len(result.Revoked) != 0 {
		t.Fatalf("without revoke_missing nothing is revoked: %+v", result)
	}
	put(true)
	if result := syncNow(); result.Outcome != "ok" || len(result.Revoked) != 1 || result.Revoked[0] != a.kid {
		t.Fatalf("revoke_missing after the source changed: %+v", result)
	}

	server.serve(http.StatusOK, jwksDocument(t, jwksKey(b, nil), jwksKey(a, map[string]any{"d": a.privateJWK().D})))
	if result := syncNow(); result.Outcome != "private_key_published" {
		t.Fatalf("published private key: %+v", result)
	}

	// Allowance: 3 JWKS events so far (register a, register b, revoke a).
	keys := make([]map[string]any, 0, 10)
	for range 10 {
		keys = append(keys, jwksKey(newClientKeyFixture(t), nil))
	}
	server.serve(http.StatusOK, jwksDocument(t, append(keys, jwksKey(b, nil))...))
	if result := syncNow(); result.Outcome != "deferred" || len(result.Registered) != clientKeyAutomatedRate-3 || len(result.Deferred) != 10-(clientKeyAutomatedRate-3) {
		t.Fatalf("registrations past the allowance are deferred: %+v", result)
	}

	// With the allowance spent, a disappearance is deferred, never dropped, and
	// the next sync cannot skip it.
	server.serve(http.StatusOK, jwksDocument(t, keys...))
	result := syncNow()
	if result.Outcome != "deferred" || !slices.Contains(result.Deferred, b.kid) || len(result.Revoked) != 0 {
		t.Fatalf("a disappearance past the allowance: %+v", result)
	}
	if result := syncNow(); result.Outcome != "deferred" || !slices.Contains(result.Deferred, b.kid) {
		t.Fatalf("a deferred disappearance was skipped: %+v", result)
	}

	// Another machine holds the claim: no fetch.
	if err := editConfig(t.Context(), s.cp, clientKeyStatusConfigKey(selfServeTenant), "test", func(status *jwksSyncStatus, _ bool) (bool, error) {
		status.RunningUntil = time.Now().Add(time.Minute).UTC().Format(time.RFC3339Nano)
		return true, nil
	}); err != nil {
		t.Fatal(err)
	}
	hits = server.hits.Load()
	if _, err := s.cp.runSourceSync(t.Context(), selfServeTenant, true); !errors.Is(err, errSyncClaimed) || server.hits.Load() != hits {
		t.Fatalf("a claimed tenant was fetched again: %v", err)
	}

	s.cp.jwks = server.fetcher(publicAddress)
	if err := editConfig(t.Context(), s.cp, clientKeyStatusConfigKey(selfServeTenant), "test", func(status *jwksSyncStatus, _ bool) (bool, error) {
		status.RunningUntil = ""
		return true, nil
	}); err != nil {
		t.Fatal(err)
	}
	hits = server.hits.Load()
	if result := syncNow(); result.Outcome != "address_refused" || server.hits.Load() != hits {
		t.Fatalf("a host resolving to loopback: %+v", result)
	}

	// Another machine takes the claim while this one fetches: this sync
	// writes no event and leaves the other machine's claim alone.
	s.cp.jwks = server.fetcher(func(netip.Addr) bool { return true })
	stolen := time.Now().Add(time.Minute).UTC().Format(time.RFC3339Nano)
	server.mu.Lock()
	server.onFetch = func() {
		if err := editConfig(context.Background(), s.cp, clientKeyStatusConfigKey(selfServeTenant), "machine-b", func(status *jwksSyncStatus, _ bool) (bool, error) {
			status.RunningUntil = stolen
			return true, nil
		}); err != nil {
			t.Error(err)
		}
	}
	server.mu.Unlock()
	server.body, server.status = jwksDocument(t, jwksKey(newClientKeyFixture(t), nil)), http.StatusOK
	before := len(s.cp.authClient.mustLedger(t, selfServeTenant).states)
	s.cp.jwksManual = manualSyncLimiter{}
	if recorder := s.do(t, owner, http.MethodPost, sourcePath+"/sync", "", nil); recorder.Code != http.StatusConflict || errorCode(t, recorder) != "sync_in_progress" {
		t.Fatalf("a sync that lost its claim: %d %s", recorder.Code, recorder.Body)
	}
	raw, _, _, err := s.cp.configRead(t.Context(), clientKeyStatusConfigKey(selfServeTenant))
	var status jwksSyncStatus
	if err != nil || json.Unmarshal(raw, &status) != nil || status.RunningUntil != stolen {
		t.Fatalf("the other machine's claim was overwritten: %v %+v", err, status)
	}
	if after := len(s.cp.authClient.mustLedger(t, selfServeTenant).states); after != before {
		t.Fatalf("a sync that lost its claim wrote %d keys", after-before)
	}
	server.mu.Lock()
	server.onFetch = nil
	server.mu.Unlock()

	if recorder := s.do(t, owner, http.MethodDelete, sourcePath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("delete source: %d %s", recorder.Code, recorder.Body)
	}
	if recorder := s.do(t, tenantAssertion(t, b), http.MethodGet, queryEventsPath, "", nil); recorder.Code != http.StatusOK {
		t.Fatalf("deleting the source keeps its keys: %d", recorder.Code)
	}
}

func (a *AuthClient) mustLedger(t *testing.T, tenant string) *clientKeyLedger {
	t.Helper()
	ledger, err := a.clientKeyLedger(t.Context(), tenant)
	if err != nil {
		t.Fatal(err)
	}
	return ledger
}
